use std::fs;
use std::io::Read;
use std::path::Path;

use entropy_core::jobs::JobError;
use tokio_util::sync::CancellationToken;

use super::check_cancelled;
use super::decode::{
    MAX_ALLOC_BYTES, MAX_DECODED_PIXELS, MAX_ENCODED_IMAGE_BYTES, checked_image_bytes,
};

struct WebpDecoder(*mut libwebp_sys::WebPAnimDecoder);

impl Drop for WebpDecoder {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPAnimDecoderDelete(self.0) };
    }
}

struct WebpMux(*mut libwebp_sys::WebPMux);

impl Drop for WebpMux {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPMuxDelete(self.0) };
    }
}

struct WebpPicture(libwebp_sys::WebPPicture);

impl Drop for WebpPicture {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPPictureFree(&mut self.0) };
    }
}

struct WebpData(libwebp_sys::WebPData);

impl Drop for WebpData {
    fn drop(&mut self) {
        unsafe { libwebp_sys::WebPFree(self.0.bytes.cast_mut().cast()) };
    }
}

fn invalid_webp(message: &str) -> JobError {
    JobError::ValidationFailed {
        message: message.into(),
    }
}

struct WebpLayout<'a> {
    width: u32,
    height: u32,
    durations: Vec<i32>,
    animation: Option<libwebp_sys::WebPMuxAnimParams>,
    metadata: Vec<([u8; 4], &'a [u8])>,
}

fn webp_features(data: &[u8]) -> Result<(u32, u32), JobError> {
    let mut features = unsafe { std::mem::zeroed::<libwebp_sys::WebPBitstreamFeatures>() };
    // Header parsing only: unlike WebPAnimDecoderNew this allocates no canvas.
    if unsafe {
        libwebp_sys::WebPGetFeaturesInternal(
            data.as_ptr(),
            data.len(),
            &mut features,
            libwebp_sys::WEBP_DECODER_ABI_VERSION as i32,
        )
    } != libwebp_sys::VP8StatusCode::VP8_STATUS_OK
    {
        return Err(invalid_webp("invalid WebP bitstream header"));
    }
    let width = u32::try_from(features.width).map_err(|_| invalid_webp("invalid WebP width"))?;
    let height = u32::try_from(features.height).map_err(|_| invalid_webp("invalid WebP height"))?;
    checked_image_bytes(width, height, 4)?;
    Ok((width, height))
}

fn webp_layout(data: &[u8]) -> Result<WebpLayout<'_>, JobError> {
    if data.len() < 12
        || data.len() as u64 > MAX_ENCODED_IMAGE_BYTES
        || &data[..4] != b"RIFF"
        || &data[8..12] != b"WEBP"
        || u64::from(u32::from_le_bytes(data[4..8].try_into().unwrap())) + 8 != data.len() as u64
    {
        return Err(invalid_webp("invalid or oversized WebP container"));
    }
    let (width, height) = webp_features(data)?;
    let mut layout = WebpLayout {
        width,
        height,
        durations: Vec::new(),
        animation: None,
        metadata: Vec::new(),
    };
    let mut offset = 12usize;
    let mut chunks = 0;
    let mut total_duration = 0i32;
    while offset < data.len() {
        chunks += 1;
        if chunks > 65_536 || data.len() - offset < 8 {
            return Err(invalid_webp("WebP chunk count/header exceeds bounds"));
        }
        let id: [u8; 4] = data[offset..offset + 4].try_into().unwrap();
        let size = u32::from_le_bytes(data[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| invalid_webp("truncated WebP chunk"))?;
        let chunk = &data[start..end];
        match &id {
            b"ANIM" => {
                if chunk.len() != 6 || layout.animation.is_some() {
                    return Err(invalid_webp(
                        "invalid or duplicate WebP animation parameters",
                    ));
                }
                layout.animation = Some(libwebp_sys::WebPMuxAnimParams {
                    bgcolor: u32::from_le_bytes(chunk[..4].try_into().unwrap()),
                    loop_count: i32::from(u16::from_le_bytes(chunk[4..6].try_into().unwrap())),
                });
            }
            b"ANMF" => {
                if chunk.len() < 16
                    || layout.animation.is_none()
                    || layout.durations.len() == 10_000
                {
                    return Err(invalid_webp("invalid WebP animation frame/count"));
                }
                let uint24 = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]);
                let x = uint24(&chunk[..3]) * 2;
                let y = uint24(&chunk[3..6]) * 2;
                let w = uint24(&chunk[6..9]) + 1;
                let h = uint24(&chunk[9..12]) + 1;
                if x.checked_add(w).is_none_or(|end| end > width)
                    || y.checked_add(h).is_none_or(|end| end > height)
                    || webp_features(&chunk[16..])? != (w, h)
                {
                    return Err(invalid_webp(
                        "WebP frame exceeds canvas or bitstream dimensions",
                    ));
                }
                let duration = uint24(&chunk[12..15]) as i32;
                total_duration = total_duration
                    .checked_add(duration)
                    .ok_or_else(|| invalid_webp("WebP duration exceeds timestamp bounds"))?;
                layout.durations.push(duration);
                let frames = layout.durations.len() as u64;
                if u64::from(width) * u64::from(height) * frames > MAX_DECODED_PIXELS
                    || checked_image_bytes(width, height, 4)? * frames > MAX_ALLOC_BYTES
                {
                    return Err(invalid_webp(
                        "WebP aggregate decoded frames exceed safety bounds",
                    ));
                }
            }
            b"ICCP" | b"EXIF" | b"XMP " => {
                if layout.metadata.iter().any(|(existing, _)| existing == &id) {
                    return Err(invalid_webp("duplicate WebP metadata chunk"));
                }
                layout.metadata.push((id, chunk));
            }
            _ => {}
        }
        offset = end
            .checked_add(size & 1)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| invalid_webp("missing WebP chunk padding"))?;
    }
    if layout.animation.is_some() != !layout.durations.is_empty() {
        return Err(invalid_webp("WebP animation parameters/frame mismatch"));
    }
    Ok(layout)
}

struct WebpWriter<'a> {
    bytes: Vec<u8>,
    limit: usize,
    cancellation: &'a CancellationToken,
}

// libwebp calls these synchronously while WebpWriter and the token are alive.
// No callback may unwind through C; allocation failure is returned to the codec.
unsafe extern "C" fn write_webp_bytes(
    data: *const u8,
    size: usize,
    picture: *const libwebp_sys::WebPPicture,
) -> i32 {
    let writer = unsafe { &mut *((*picture).custom_ptr.cast::<WebpWriter<'_>>()) };
    if writer.cancellation.is_cancelled()
        || writer
            .bytes
            .len()
            .checked_add(size)
            .is_none_or(|end| end > writer.limit)
        || writer.bytes.try_reserve(size).is_err()
    {
        return 0;
    }
    if size != 0 {
        writer
            .bytes
            .extend_from_slice(unsafe { std::slice::from_raw_parts(data, size) });
    }
    1
}

unsafe extern "C" fn webp_progress(_percent: i32, picture: *const libwebp_sys::WebPPicture) -> i32 {
    let token = unsafe { &*((*picture).user_data.cast::<CancellationToken>()) };
    i32::from(!token.is_cancelled())
}

fn encode_webp_frame(
    rgba: *const u8,
    width: u32,
    height: u32,
    quality: Option<u8>,
    limit: usize,
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, JobError> {
    check_cancelled(cancellation)?;
    checked_image_bytes(width, height, 4)?;
    let mut config = unsafe { std::mem::zeroed::<libwebp_sys::WebPConfig>() };
    if unsafe {
        libwebp_sys::WebPConfigInitInternal(
            &mut config,
            libwebp_sys::WebPPreset::WEBP_PRESET_DEFAULT,
            f32::from(quality.unwrap_or(75)),
            libwebp_sys::WEBP_ENCODER_ABI_VERSION as i32,
        )
    } == 0
    {
        return Err(invalid_webp("WebP encoder ABI initialization failed"));
    }
    config.lossless = i32::from(quality.is_none());
    // Do not discard RGB under fully transparent pixels, even in lossless mode.
    config.exact = 1;
    config.alpha_quality = 100;
    if unsafe { libwebp_sys::WebPValidateConfig(&config) } == 0 {
        return Err(invalid_webp("invalid WebP encoding quality/configuration"));
    }
    let mut pic = unsafe { std::mem::zeroed::<libwebp_sys::WebPPicture>() };
    if unsafe {
        libwebp_sys::WebPPictureInitInternal(&mut pic, libwebp_sys::WEBP_ENCODER_ABI_VERSION as i32)
    } == 0
    {
        return Err(invalid_webp("WebP picture ABI initialization failed"));
    }
    let mut pic = WebpPicture(pic);
    pic.0.width = width as i32;
    pic.0.height = height as i32;
    // Import directly to ARGB: the default YUV420 import destroys lossless RGB.
    pic.0.use_argb = 1;
    let mut writer = WebpWriter {
        bytes: Vec::new(),
        limit,
        cancellation,
    };
    pic.0.writer = Some(write_webp_bytes);
    pic.0.custom_ptr = std::ptr::from_mut(&mut writer).cast();
    pic.0.progress_hook = Some(webp_progress);
    pic.0.user_data = std::ptr::from_ref(cancellation).cast_mut().cast();
    if unsafe { libwebp_sys::WebPPictureImportRGBA(&mut pic.0, rgba, width as i32 * 4) } == 0 {
        return Err(invalid_webp("failed to import WebP RGBA pixels"));
    }
    let encoded = unsafe { libwebp_sys::WebPEncode(&config, &mut pic.0) };
    check_cancelled(cancellation)?;
    if encoded == 0 {
        return Err(JobError::EngineFailed {
            message: format!("WebP frame encoding failed: {:?}", pic.0.error_code),
        });
    }
    Ok(writer.bytes)
}

fn mux_ok(result: libwebp_sys::WebPMuxError) -> Result<(), JobError> {
    if result == libwebp_sys::WebPMuxError::WEBP_MUX_OK {
        Ok(())
    } else {
        Err(JobError::EngineFailed {
            message: format!("WebP mux failed: {result:?}"),
        })
    }
}

pub(super) fn recompress_webp(
    input: &Path,
    dest: &Path,
    quality: Option<u8>,
    strip_metadata: bool,
    cancellation: &CancellationToken,
) -> Result<(), JobError> {
    check_cancelled(cancellation)?;
    // Bound the read itself, not only a metadata check before a racing fs::read.
    let mut data = Vec::new();
    fs::File::open(input)
        .and_then(|file| {
            file.take(MAX_ENCODED_IMAGE_BYTES + 1)
                .read_to_end(&mut data)
        })
        .map_err(|error| JobError::EngineFailed {
            message: error.to_string(),
        })?;
    let layout = webp_layout(&data)?;
    check_cancelled(cancellation)?;
    let source = libwebp_sys::WebPData {
        bytes: data.as_ptr(),
        size: data.len(),
    };
    let mut options = unsafe { std::mem::zeroed::<libwebp_sys::WebPAnimDecoderOptions>() };
    if unsafe {
        libwebp_sys::WebPAnimDecoderOptionsInitInternal(
            &mut options,
            libwebp_sys::WEBP_DEMUX_ABI_VERSION as i32,
        )
    } == 0
    {
        return Err(invalid_webp("WebP decoder ABI initialization failed"));
    }
    options.color_mode = libwebp_sys::WEBP_CSP_MODE::MODE_RGBA;
    let decoder = unsafe {
        libwebp_sys::WebPAnimDecoderNewInternal(
            &source,
            &options,
            libwebp_sys::WEBP_DEMUX_ABI_VERSION as i32,
        )
    };
    if decoder.is_null() {
        return Err(invalid_webp("failed to create WebP animation decoder"));
    }
    let decoder = WebpDecoder(decoder);
    let mut info = unsafe { std::mem::zeroed::<libwebp_sys::WebPAnimInfo>() };
    let frame_count = layout.durations.len().max(1);
    if unsafe { libwebp_sys::WebPAnimDecoderGetInfo(decoder.0, &mut info) } == 0
        || (info.canvas_width, info.canvas_height) != (layout.width, layout.height)
        || info.frame_count as usize != frame_count
    {
        return Err(invalid_webp(
            "WebP decoded canvas/frame count differs from preflight",
        ));
    }
    let mux = unsafe { libwebp_sys::WebPNewInternal(libwebp_sys::WEBP_MUX_ABI_VERSION as i32) };
    if mux.is_null() {
        return Err(invalid_webp("failed to allocate WebP mux"));
    }
    let mux = WebpMux(mux);
    mux_ok(unsafe {
        libwebp_sys::WebPMuxSetCanvasSize(mux.0, layout.width as i32, layout.height as i32)
    })?;
    if let Some(animation) = &layout.animation {
        mux_ok(unsafe { libwebp_sys::WebPMuxSetAnimationParams(mux.0, animation) })?;
    }
    let mut encoded_bytes = 0usize;
    if !strip_metadata {
        for (id, chunk) in &layout.metadata {
            let chunk_data = libwebp_sys::WebPData {
                bytes: chunk.as_ptr(),
                size: chunk.len(),
            };
            mux_ok(unsafe {
                libwebp_sys::WebPMuxSetChunk(mux.0, id.as_ptr().cast(), &chunk_data, 1)
            })?;
            encoded_bytes += chunk.len();
        }
    }
    let mut previous_end = 0i32;
    for frame in 0..frame_count {
        check_cancelled(cancellation)?;
        let mut rgba = std::ptr::null_mut();
        let mut end = 0;
        if unsafe { libwebp_sys::WebPAnimDecoderHasMoreFrames(decoder.0) } == 0
            || unsafe { libwebp_sys::WebPAnimDecoderGetNext(decoder.0, &mut rgba, &mut end) } == 0
            || rgba.is_null()
        {
            return Err(invalid_webp("WebP source frame decoding failed"));
        }
        if let Some(duration) = layout.durations.get(frame)
            && end.checked_sub(previous_end) != Some(*duration)
        {
            return Err(invalid_webp(
                "WebP decoded frame timing differs from source",
            ));
        }
        // Reserve container overhead before encoding, and bound every write.
        encoded_bytes = encoded_bytes
            .checked_add(32)
            .filter(|bytes| *bytes <= MAX_ENCODED_IMAGE_BYTES as usize - 64)
            .ok_or_else(|| invalid_webp("WebP encoded animation exceeds size limit"))?;
        let encoded = encode_webp_frame(
            rgba,
            layout.width,
            layout.height,
            quality,
            MAX_ENCODED_IMAGE_BYTES as usize - 64 - encoded_bytes,
            cancellation,
        )?;
        encoded_bytes += encoded.len();
        let bitstream = libwebp_sys::WebPData {
            bytes: encoded.as_ptr(),
            size: encoded.len(),
        };
        if layout.animation.is_some() {
            // Mux full composited frames explicitly. WebPAnimEncoder may merge
            // identical frames or drop zero-duration frames; that is not an
            // exact sequence-preserving recompression. Duration is end-start,
            // with the first frame starting at zero and the actual final end.
            let frame_info = libwebp_sys::WebPMuxFrameInfo {
                bitstream,
                x_offset: 0,
                y_offset: 0,
                duration: end - previous_end,
                id: libwebp_sys::WebPChunkId::WEBP_CHUNK_ANMF,
                dispose_method: libwebp_sys::WebPMuxAnimDispose::WEBP_MUX_DISPOSE_NONE,
                blend_method: libwebp_sys::WebPMuxAnimBlend::WEBP_MUX_NO_BLEND,
                pad: [0],
            };
            mux_ok(unsafe { libwebp_sys::WebPMuxPushFrame(mux.0, &frame_info, 1) })?;
        } else {
            mux_ok(unsafe { libwebp_sys::WebPMuxSetImage(mux.0, &bitstream, 1) })?;
        }
        previous_end = end;
    }
    if unsafe { libwebp_sys::WebPAnimDecoderHasMoreFrames(decoder.0) } != 0 {
        return Err(invalid_webp(
            "WebP decoder produced unexpected extra frames",
        ));
    }
    check_cancelled(cancellation)?;
    let mut assembled = WebpData(libwebp_sys::WebPData {
        bytes: std::ptr::null(),
        size: 0,
    });
    mux_ok(unsafe { libwebp_sys::WebPMuxAssemble(mux.0, &mut assembled.0) })?;
    if assembled.0.bytes.is_null()
        || assembled.0.size == 0
        || assembled.0.size as u64 > MAX_ENCODED_IMAGE_BYTES
    {
        return Err(invalid_webp("invalid WebP mux output size"));
    }
    check_cancelled(cancellation)?;
    let bytes = unsafe { std::slice::from_raw_parts(assembled.0.bytes, assembled.0.size) };
    fs::write(dest, bytes).map_err(|error| JobError::EngineFailed {
        message: format!("failed to write recompressed WebP: {error}"),
    })?;
    check_cancelled(cancellation)
}
