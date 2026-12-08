//! Object-level PDF compression. All entry points that inspect document contents
//! run in the PDF worker, not in the job host.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Write};

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{PixelType, Resizer};
use flate2::{Compression, write::ZlibEncoder};
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::{ExtendedColorType, ImageDecoder};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::image_backend::{checked_image_bytes, image_limits};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LossyRoute {
    Ghostscript,
    Preserve,
    Signed,
}

fn resolved<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    let value = doc.dereference(dict.get(key).ok()?).ok()?.1;
    (!matches!(value, Object::Null)).then_some(value)
}

fn name<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    resolved(doc, dict, key)?.as_name().ok()
}

fn children<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> lopdf::Result<&'a [Object]> {
    if !dict.has(key) {
        return Ok(&[]);
    }
    let (_, object) = doc.dereference(dict.get(key)?)?;
    if matches!(object, Object::Null) {
        return Ok(&[]);
    }
    Ok(object.as_array()?)
}

fn fields(doc: &Document) -> lopdf::Result<&[Object]> {
    let catalog = doc.catalog()?;
    if !catalog.has(b"AcroForm") {
        return Ok(&[]);
    }
    let (_, form) = doc.dereference(catalog.get(b"AcroForm")?)?;
    if matches!(form, Object::Null) {
        return Ok(&[]);
    }
    children(doc, form.as_dict()?, b"Fields")
}

/// Visit actual fields, not their separate widget annotations. Type and value
/// are inheritable; check signatures on nonterminal nodes as well.
fn visit_fields(
    doc: &Document,
    mut visit: impl FnMut(Option<&[u8]>, Option<&Object>, bool) -> Result<bool, &'static str>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut seen = HashSet::new();
    let mut budget = 500_000usize;
    let roots = fields(doc)?;
    if roots.len() > budget {
        return Err("PDF field tree exceeds safety limits".into());
    }
    let mut pending: Vec<_> = roots.iter().rev().map(|f| (f, None, None, 0)).collect();
    while let Some((field, inherited_type, inherited_value, depth)) = pending.pop() {
        if depth >= 64 || budget == 0 {
            return Err("PDF field tree exceeds safety limits".into());
        }
        budget -= 1;
        let (id, field) = doc.dereference(field)?;
        if id.is_some_and(|id| !seen.insert(id)) {
            return Err("PDF field tree contains a repeated field reference".into());
        }
        let field = field.as_dict()?;
        let field_type = match field.get(b"FT") {
            Ok(value) => Some(doc.dereference(value)?.1.as_name()?),
            Err(_) => inherited_type,
        };
        let value = match field.get(b"V") {
            Ok(value) => {
                let value = doc.dereference(value)?.1;
                (!matches!(value, Object::Null)).then_some(value)
            }
            Err(_) => inherited_value,
        };
        if field_type == Some(b"Sig") && value.is_some() && visit(field_type, value, false)? {
            return Ok(true);
        }
        let previous_len = pending.len();
        let kids = children(doc, field, b"Kids")?;
        if kids.len() > budget.saturating_sub(previous_len) {
            return Err("PDF field tree exceeds safety limits".into());
        }
        for kid in kids.iter().rev() {
            let kid_dict = doc.dereference(kid)?.1.as_dict()?;
            // A widget merged with a field has its own field name. A pure
            // widget is not a second terminal field with an inherited value.
            if name(doc, kid_dict, b"Subtype") == Some(b"Widget")
                && ![b"T".as_slice(), b"FT", b"V", b"Kids"]
                    .iter()
                    .any(|k| kid_dict.has(k))
            {
                continue;
            }
            pending.push((kid, field_type, value, depth + 1));
        }
        if pending.len() == previous_len && visit(field_type, value, true)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn is_signed(doc: &Document) -> Result<bool, Box<dyn std::error::Error>> {
    visit_fields(doc, |kind, value, _| {
        Ok(kind == Some(b"Sig") && value.is_some())
    })
}

pub(super) fn lossy_route(doc: &Document) -> Result<LossyRoute, Box<dyn std::error::Error>> {
    if is_signed(doc)? {
        return Ok(LossyRoute::Signed);
    }
    let catalog = doc.catalog()?;
    let marked = resolved(doc, catalog, b"MarkInfo")
        .and_then(|info| info.as_dict().ok())
        .and_then(|info| resolved(doc, info, b"Marked"));
    let attachments = resolved(doc, catalog, b"Names")
        .and_then(|names| names.as_dict().ok())
        .is_some_and(|names| names.has(b"EmbeddedFiles"));
    let preserve = !fields(doc)?.is_empty()
        || catalog.has(b"StructTreeRoot")
        || matches!(marked, Some(Object::Boolean(true)))
        || catalog.has(b"Lang")
        || catalog.has(b"OCProperties")
        || attachments
        || doc
            .objects
            .values()
            .any(|object| has_embedded_file(doc, object, 0));
    Ok(if preserve {
        LossyRoute::Preserve
    } else {
        LossyRoute::Ghostscript
    })
}

fn has_embedded_file(doc: &Document, object: &Object, depth: usize) -> bool {
    // References are scanned once at the top level. Unknown deeply nested
    // objects conservatively use the preserving route.
    if depth == 32 {
        return true;
    }
    let dict = match object {
        Object::Stream(stream) => {
            if name(doc, &stream.dict, b"Type") == Some(b"EmbeddedFile") {
                return true;
            }
            &stream.dict
        }
        Object::Dictionary(dict) => dict,
        Object::Array(items) => {
            return items
                .iter()
                .any(|item| has_embedded_file(doc, item, depth + 1));
        }
        _ => return false,
    };
    resolved(doc, dict, b"AF").is_some_and(|value| value.as_array().is_ok())
        || resolved(doc, dict, b"EF").is_some_and(|value| value.as_dict().is_ok())
        || dict
            .iter()
            .any(|(_, value)| has_embedded_file(doc, value, depth + 1))
}

#[derive(PartialEq, Eq)]
pub(super) struct Structure {
    pages: usize,
    tags: bool,
    outlines: bool,
    lang: Option<blake3::Hash>,
    field_count: usize,
    field_values: blake3::Hash,
}

impl Structure {
    pub(super) fn read(doc: &Document) -> Result<Self, Box<dyn std::error::Error>> {
        let catalog = doc.catalog()?;
        let mut field_values = blake3::Hasher::new();
        let mut field_count = 0;
        let mut budget = 64 * 1024 * 1024;
        let lang = resolved(doc, catalog, b"Lang")
            .map(|lang| {
                let mut hash = blake3::Hasher::new();
                hash_value(doc, lang, &mut hash, &mut budget, 0)?;
                Ok::<_, &'static str>(hash.finalize())
            })
            .transpose()?;
        visit_fields(doc, |_, value, terminal| {
            if terminal {
                field_count += 1;
                field_values.update(&[u8::from(value.is_some())]);
                if let Some(value) = value {
                    hash_value(doc, value, &mut field_values, &mut budget, 0)?;
                }
            }
            Ok(false)
        })?;
        Ok(Self {
            pages: doc.page_iter().count(),
            tags: resolved(doc, catalog, b"StructTreeRoot").is_some(),
            outlines: resolved(doc, catalog, b"Outlines").is_some(),
            lang,
            field_count,
            field_values: field_values.finalize(),
        })
    }
    pub(super) fn fingerprint(&self) -> blake3::Hash {
        let mut hash = blake3::Hasher::new();
        hash.update(&self.pages.to_le_bytes());
        hash.update(&[u8::from(self.tags), u8::from(self.outlines)]);
        if let Some(lang) = self.lang {
            hash.update(lang.as_bytes());
        }
        hash.update(&self.field_count.to_le_bytes());
        hash.update(self.field_values.as_bytes());
        hash.finalize()
    }
}

fn hash_value(
    doc: &Document,
    value: &Object,
    hash: &mut blake3::Hasher,
    budget: &mut usize,
    depth: usize,
) -> Result<(), &'static str> {
    if depth >= 32 {
        return Err("PDF field value exceeds nesting limit");
    }
    let (_, value) = doc
        .dereference(value)
        .map_err(|_| "invalid PDF field value reference")?;
    fn write(
        hash: &mut blake3::Hasher,
        budget: &mut usize,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        *budget = budget
            .checked_sub(bytes.len())
            .ok_or("PDF field values exceed size limit")?;
        hash.update(bytes);
        Ok(())
    }
    fn blob(
        hash: &mut blake3::Hasher,
        budget: &mut usize,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        write(hash, budget, &bytes.len().to_le_bytes())?;
        write(hash, budget, bytes)
    }
    let dict = match value {
        Object::Null => return write(hash, budget, b"0"),
        Object::Boolean(value) => return write(hash, budget, &[b'b', u8::from(*value)]),
        Object::Integer(value) => {
            write(hash, budget, b"i")?;
            return write(hash, budget, &value.to_le_bytes());
        }
        Object::Real(value) => {
            write(hash, budget, b"r")?;
            return write(hash, budget, &value.to_le_bytes());
        }
        Object::Name(bytes) | Object::String(bytes, _) => {
            write(
                hash,
                budget,
                if matches!(value, Object::Name(_)) {
                    b"n"
                } else {
                    b"s"
                },
            )?;
            return blob(hash, budget, bytes);
        }
        Object::Array(values) => {
            write(hash, budget, b"a")?;
            write(hash, budget, &values.len().to_le_bytes())?;
            for value in values {
                hash_value(doc, value, hash, budget, depth + 1)?;
            }
            return Ok(());
        }
        Object::Dictionary(dict) => {
            write(hash, budget, b"d")?;
            dict
        }
        Object::Stream(stream) => {
            // Raw content and its decoding dictionary are preserved together.
            write(hash, budget, b"S")?;
            blob(hash, budget, &stream.content)?;
            &stream.dict
        }
        Object::Reference(_) => unreachable!("dereference resolves references"),
    };
    write(hash, budget, &dict.len().to_le_bytes())?;
    for (key, value) in dict.iter() {
        blob(hash, budget, key)?;
        hash_value(doc, value, hash, budget, depth + 1)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Profile {
    dpi: f64,
    fallback_edge: Option<u32>,
    jpeg_quality: u8,
}

impl Profile {
    fn for_quality(quality: u8) -> Self {
        let (dpi, fallback_edge, jpeg_quality) = match quality {
            85.. => (300., None, 85),
            75..=84 => (150., Some(2400), 75),
            _ => (100., Some(1600), 65),
        };
        Self {
            dpi,
            fallback_edge,
            jpeg_quality,
        }
    }
}

#[derive(Clone, Copy)]
struct Linear([f64; 4]);

impl Linear {
    const IDENTITY: Self = Self([1., 0., 0., 1.]);

    fn from_operands(operands: &[Object]) -> Option<Self> {
        let [a, b, c, d, _, _] = operands else {
            return None;
        };
        let number = |v: &Object| match v {
            Object::Integer(i) => Some(*i as f64),
            Object::Real(x) if x.is_finite() => Some(f64::from(*x)),
            _ => None,
        };
        Some(Self([number(a)?, number(b)?, number(c)?, number(d)?]))
    }

    fn append(self, next: Self) -> Self {
        let [a, b, c, d] = self.0;
        let [e, f, g, h] = next.0;
        Self([a * e + c * f, b * e + d * f, a * g + c * h, b * g + d * h])
    }

    fn lengths(self) -> (f64, f64) {
        let [a, b, c, d] = self.0;
        (a.hypot(b), c.hypot(d))
    }
}

const MAX_CONTENT_STREAM: usize = 8 * 1024 * 1024;

struct Placements<'a> {
    doc: &'a Document,
    sizes: HashMap<ObjectId, (f64, f64)>,
    bytes_left: usize,
    operations_left: usize,
}

impl<'a> Placements<'a> {
    fn scan(doc: &'a Document) -> (HashMap<ObjectId, (f64, f64)>, bool) {
        let mut this = Self {
            doc,
            sizes: HashMap::new(),
            bytes_left: 64 * 1024 * 1024,
            operations_left: 1_000_000,
        };
        let mut complete = true;
        for page_id in doc.page_iter() {
            complete &= this.page(page_id).is_some();
            if this.bytes_left == 0 || this.operations_left == 0 {
                complete = false;
                break;
            }
        }
        (this.sizes, complete)
    }

    fn page(&mut self, id: ObjectId) -> Option<()> {
        let page = self.doc.get_dictionary(id).ok()?;
        let Some(contents) = resolved(self.doc, page, b"Contents") else {
            return Some(());
        };
        let resources = inherited_resources(self.doc, id);
        let unit = resolved(self.doc, page, b"UserUnit").map_or(Some(1.), |obj| {
            let value = f64::from(obj.as_float().ok()?);
            (value.is_finite() && value > 0.).then_some(value)
        })?;
        let data = match contents {
            Object::Array(streams) => {
                let mut data = Vec::new();
                for stream in streams {
                    let stream = self.doc.dereference(stream).ok()?.1.as_stream().ok()?;
                    let max = MAX_CONTENT_STREAM.checked_sub(data.len() + 1)?;
                    data.extend_from_slice(&self.decode(stream, max)?);
                    data.push(b'\n');
                }
                Cow::Owned(data)
            }
            Object::Stream(stream) => self.decode(stream, MAX_CONTENT_STREAM)?,
            _ => return None,
        };
        self.operations(&data, resources, Linear([unit, 0., 0., unit]), 0)
    }

    fn decode(&mut self, stream: &'a Stream, max: usize) -> Option<Cow<'a, [u8]>> {
        let max = max.min(self.bytes_left);
        self.bytes_left = self.bytes_left.checked_sub(stream.content.len())?;
        if stream.dict.has(b"F") {
            return None;
        }
        let decoded = if stream.dict.has(b"Filter") {
            stream.filters().ok()?;
            if stream
                .dict
                .get(b"DecodeParms")
                .is_ok_and(|value| matches!(value, Object::Reference(_)))
            {
                return None;
            }
            stream
                .decompressed_content_with_limit(max.min(self.bytes_left))
                .ok()?
        } else {
            if stream.content.len() > max {
                return None;
            }
            return Some(Cow::Borrowed(&stream.content));
        };
        self.bytes_left = self.bytes_left.saturating_sub(decoded.len());
        Some(Cow::Owned(decoded))
    }

    fn operations(
        &mut self,
        data: &[u8],
        resources: Option<&'a Dictionary>,
        mut ctm: Linear,
        depth: usize,
    ) -> Option<()> {
        let mut stack = Vec::new();
        let xobjects = resources
            .and_then(|res| resolved(self.doc, res, b"XObject"))
            .and_then(|obj| obj.as_dict().ok());
        let mut complete = true;
        for op in Content::<Vec<Operation>>::decode_iter(data) {
            self.operations_left = self.operations_left.checked_sub(1)?;
            let op = op.ok()?;
            match op.operator.as_str() {
                "q" if stack.len() < 128 => stack.push(ctm),
                "q" => return None,
                "Q" => ctm = stack.pop()?,
                "cm" => ctm = ctm.append(Linear::from_operands(&op.operands)?),
                "Do" => {
                    let resource = op.operands.first()?.as_name().ok()?;
                    let (id, object) = self.doc.dereference(xobjects?.get(resource).ok()?).ok()?;
                    let stream = object.as_stream().ok()?;
                    match name(self.doc, &stream.dict, b"Subtype") {
                        Some(b"Image") => {
                            let (x, y) = ctm.lengths();
                            if x.is_finite()
                                && y.is_finite()
                                && x > 0.
                                && y > 0.
                                && let Some(id) = id
                            {
                                let size = self.sizes.entry(id).or_default();
                                *size = (size.0.max(x), size.1.max(y));
                            }
                        }
                        Some(b"Form") => {
                            complete &= self.form(stream, resources, ctm, depth + 1).is_some();
                        }
                        _ => complete = false,
                    }
                }
                _ => {}
            }
        }
        complete.then_some(())
    }

    fn form(
        &mut self,
        stream: &'a Stream,
        parent_resources: Option<&'a Dictionary>,
        ctm: Linear,
        depth: usize,
    ) -> Option<()> {
        if depth > 16 {
            return None;
        }
        let transform = match resolved(self.doc, &stream.dict, b"Matrix") {
            Some(matrix) => Linear::from_operands(matrix.as_array().ok()?)?,
            None => Linear::IDENTITY,
        };
        let resources = match resolved(self.doc, &stream.dict, b"Resources") {
            Some(resources) => Some(resources.as_dict().ok()?),
            None => parent_resources,
        };
        let data = self.decode(stream, MAX_CONTENT_STREAM)?;
        self.operations(&data, resources, ctm.append(transform), depth)
    }
}

fn inherited_resources(doc: &Document, mut id: ObjectId) -> Option<&Dictionary> {
    for _ in 0..32 {
        let page = doc.get_dictionary(id).ok()?;
        if let Some(resources) = resolved(doc, page, b"Resources") {
            return resources.as_dict().ok();
        }
        id = page.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

#[derive(Clone, Copy)]
struct Raster {
    width: u32,
    height: u32,
    channels: u8,
}

impl Raster {
    fn read(doc: &Document, stream: &Stream) -> Option<Self> {
        let dict = &stream.dict;
        if name(doc, dict, b"Subtype") != Some(b"Image")
            || !matches!(
                resolved(doc, dict, b"BitsPerComponent"),
                Some(Object::Integer(8))
            )
            || matches!(
                resolved(doc, dict, b"ImageMask"),
                Some(Object::Boolean(true))
            )
            || [b"Decode".as_slice(), b"Mask", b"F", b"Alternates"]
                .iter()
                .any(|key| dict.has(key))
        {
            return None;
        }
        let channels = match resolved(doc, dict, b"ColorSpace")? {
            Object::Name(name) if name == b"DeviceGray" => 1,
            Object::Name(name) if name == b"DeviceRGB" => 3,
            Object::Array(values) => {
                let [Object::Name(space), profile] = values.as_slice() else {
                    return None;
                };
                if space != b"ICCBased" {
                    return None;
                }
                let profile = doc.dereference(profile).ok()?.1.as_stream().ok()?;
                match resolved(doc, &profile.dict, b"N")?.as_i64().ok()? {
                    channels @ (1 | 3) => channels as u8,
                    _ => return None,
                }
            }
            _ => return None,
        };
        let width = u32::try_from(resolved(doc, dict, b"Width")?.as_i64().ok()?).ok()?;
        let height = u32::try_from(resolved(doc, dict, b"Height")?.as_i64().ok()?).ok()?;
        checked_image_bytes(width, height, u64::from(channels).max(4)).ok()?;
        Some(Self {
            width,
            height,
            channels,
        })
    }

    fn decode(self, stream: &Stream, allow_raw: bool) -> Option<Cow<'_, [u8]>> {
        if stream.content.len() > 64 * 1024 * 1024 {
            return None;
        }
        let bytes = self.width as usize * self.height as usize * self.channels as usize;
        if !stream.dict.has(b"Filter") && allow_raw {
            return (stream.content.len() == bytes).then_some(Cow::Borrowed(&stream.content));
        }
        let filters = stream.filters().ok()?;
        let [filter] = filters.as_slice() else {
            return None;
        };
        let params = match stream.dict.get(b"DecodeParms") {
            Err(_) | Ok(Object::Null) => None,
            Ok(Object::Dictionary(dict)) => Some(dict),
            Ok(Object::Array(values)) => match values.as_slice() {
                [Object::Null] => None,
                [Object::Dictionary(dict)] => Some(dict),
                _ => return None,
            },
            _ => return None,
        };
        let pixels = match *filter {
            b"FlateDecode" => {
                let mut overhead = 0;
                if let Some(params) = params {
                    let read = |key: &[u8], default| match params.get(key) {
                        Ok(value) => value.as_i64().ok(),
                        Err(_) => Some(default),
                    };
                    match read(b"Predictor", 1)? {
                        1 => {}
                        p @ (2 | 10..=15) => {
                            if read(b"Colors", 1)? != i64::from(self.channels)
                                || read(b"Columns", 1)? != i64::from(self.width)
                                || read(b"BitsPerComponent", 8)? != 8
                            {
                                return None;
                            }
                            if p >= 10 {
                                overhead = self.height as usize;
                            }
                        }
                        _ => return None,
                    }
                }
                stream
                    .decompressed_content_with_limit(bytes + overhead)
                    .ok()?
            }
            b"DCTDecode" if params.is_none_or(Dictionary::is_empty) => {
                let mut jpeg = JpegDecoder::new(Cursor::new(&stream.content)).ok()?;
                jpeg.set_limits(image_limits()).ok()?;
                if jpeg.dimensions() != (self.width, self.height)
                    || jpeg.color_type().channel_count() != self.channels
                {
                    return None;
                }
                let mut pixels = vec![0; bytes];
                jpeg.read_image(&mut pixels).ok()?;
                pixels
            }
            _ => return None,
        };
        (pixels.len() == bytes).then_some(Cow::Owned(pixels))
    }

    fn target(self, profile: Profile, placement: Option<(f64, f64)>, complete: bool) -> (u32, u32) {
        let scale = placement.map(|(x, y)| {
            (x / f64::from(self.width)).max(y / f64::from(self.height)) * profile.dpi / 72.
        });
        let fallback = || {
            profile.fallback_edge.map_or(1., |edge| {
                f64::from(edge) / f64::from(self.width.max(self.height))
            })
        };
        let scale = match scale {
            Some(scale) if complete => scale,
            Some(scale) => scale.max(fallback()),
            None => fallback(),
        }
        .min(1.);
        (
            (f64::from(self.width) * scale).ceil().max(1.) as u32,
            (f64::from(self.height) * scale).ceil().max(1.) as u32,
        )
    }

    fn resize<'a>(self, pixels: Cow<'a, [u8]>, size: (u32, u32)) -> Option<Cow<'a, [u8]>> {
        if size == (self.width, self.height) {
            return Some(pixels);
        }
        let pixel_type = if self.channels == 1 {
            PixelType::U8
        } else {
            PixelType::U8x3
        };
        let input = ImageRef::new(self.width, self.height, &pixels, pixel_type).ok()?;
        let mut output = Image::new(size.0, size.1, pixel_type);
        Resizer::new().resize(&input, &mut output, None).ok()?;
        Some(Cow::Owned(output.into_vec()))
    }
}

fn replace(stream: &mut Stream, bytes: Vec<u8>, (width, height): (u32, u32), filter: &str) {
    stream.set_content(bytes);
    stream.dict.set("Width", i64::from(width));
    stream.dict.set("Height", i64::from(height));
    stream.dict.set("BitsPerComponent", 8);
    stream.dict.set("Filter", filter);
    stream.dict.remove(b"DecodeParms");
}

/// Count all direct references to known soft masks. An indirectly aliased mask
/// or one shared with any other object cannot be resized safely in isolation.
fn mask_references(doc: &Document) -> HashMap<ObjectId, usize> {
    fn count(object: &Object, masks: &mut HashMap<ObjectId, usize>) {
        match object {
            Object::Reference(id) => {
                if let Some(count) = masks.get_mut(id) {
                    *count += 1;
                }
            }
            Object::Array(arr) => arr.iter().for_each(|obj| count(obj, masks)),
            Object::Dictionary(dict) => dict.iter().for_each(|(_, obj)| count(obj, masks)),
            Object::Stream(stream) => stream.dict.iter().for_each(|(_, obj)| count(obj, masks)),
            _ => {}
        }
    }
    let mut masks = HashMap::new();
    for obj in doc.objects.values() {
        if let Object::Stream(stream) = obj
            && let Ok(mask) = stream.dict.get(b"SMask")
            && let Ok((Some(id), _)) = doc.dereference(mask)
        {
            masks.insert(id, 0);
        }
    }
    if !masks.is_empty() {
        for object in doc.objects.values() {
            count(object, &mut masks);
        }
        for (_, object) in doc.trailer.iter() {
            count(object, &mut masks);
        }
    }
    masks
}

fn resized_mask(
    doc: &Document,
    parent: &Dictionary,
    references: &HashMap<ObjectId, usize>,
    size: (u32, u32),
) -> Option<(ObjectId, Vec<u8>)> {
    let mask = parent.get(b"SMask").ok()?;
    let (id, object) = doc.dereference(mask).ok()?;
    let id = id?;
    if mask.as_reference().ok()? != id || references.get(&id) != Some(&1) {
        return None;
    }
    let stream = object.as_stream().ok()?;
    let raster = Raster::read(doc, stream)?;
    if raster.channels != 1
        || name(doc, &stream.dict, b"ColorSpace") != Some(b"DeviceGray")
        || stream.dict.has(b"SMask")
        || size.0 > raster.width
        || size.1 > raster.height
        || (stream.dict.has(b"Filter") && stream.filters().ok()?.as_slice() != [b"FlateDecode"])
    {
        return None;
    }
    let pixels = raster.resize(raster.decode(stream, true)?, size)?;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&pixels).ok()?;
    Some((id, encoder.finish().ok()?))
}

fn recompress_one(
    doc: &Document,
    id: ObjectId,
    profile: Profile,
    placement: Option<(f64, f64)>,
    complete: bool,
    references: &HashMap<ObjectId, usize>,
) -> Option<Replacement> {
    let stream = doc.objects.get(&id)?.as_stream().ok()?;
    let raster = Raster::read(doc, stream)?;
    let original_size = (raster.width, raster.height);
    let mut size = raster.target(profile, placement, complete);
    let mut mask = None;
    if size != original_size
        && stream.dict.has(b"SMask")
        && name(doc, &stream.dict, b"SMask") != Some(b"None")
    {
        mask = resized_mask(doc, &stream.dict, references, size);
        if mask.is_none() {
            size = original_size;
        }
    }
    let pixels = raster.resize(raster.decode(stream, false)?, size)?;
    let color = if raster.channels == 1 {
        ExtendedColorType::L8
    } else {
        ExtendedColorType::Rgb8
    };
    let mut jpeg = SmallerStream {
        bytes: Vec::new(),
        original_len: stream.content.len(),
    };
    JpegEncoder::new_with_quality(&mut jpeg, profile.jpeg_quality)
        .encode(&pixels, size.0, size.1, color)
        .ok()?;
    let jpeg = jpeg.bytes;
    if let Some((mask_id, bytes)) = &mask {
        let before = doc.objects.get(mask_id)?.as_stream().ok()?.content.len();
        if jpeg.len() + bytes.len() >= stream.content.len() + before {
            return None;
        }
    }
    Some(Replacement { size, jpeg, mask })
}

/// Stop JPEG encoding as soon as it can no longer beat the original.
struct SmallerStream {
    bytes: Vec<u8>,
    original_len: usize,
}

impl Write for SmallerStream {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() >= self.original_len - self.bytes.len() {
            return Err(std::io::Error::other("replacement stream is not smaller"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Replacement {
    size: (u32, u32),
    jpeg: Vec<u8>,
    mask: Option<(ObjectId, Vec<u8>)>,
}

pub(super) fn recompress(doc: &mut Document, quality: u8) {
    let (placements, complete) = Placements::scan(doc);
    let masks = mask_references(doc);
    let ids: Vec<_> = doc
        .objects
        .iter()
        .filter_map(|(&id, object)| {
            let stream = object.as_stream().ok()?;
            (name(doc, &stream.dict, b"Subtype") == Some(b"Image") && !masks.contains_key(&id))
                .then_some(id)
        })
        .collect();
    let profile = Profile::for_quality(quality);
    for id in ids {
        if let Some(Replacement { size, jpeg, mask }) = recompress_one(
            doc,
            id,
            profile,
            placements.get(&id).copied(),
            complete,
            &masks,
        ) {
            replace(
                doc.objects.get_mut(&id).unwrap().as_stream_mut().unwrap(),
                jpeg,
                size,
                "DCTDecode",
            );
            if let Some((mask_id, bytes)) = mask {
                replace(
                    doc.objects
                        .get_mut(&mask_id)
                        .unwrap()
                        .as_stream_mut()
                        .unwrap(),
                    bytes,
                    size,
                    "FlateDecode",
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
