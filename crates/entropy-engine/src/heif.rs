// SPDX-License-Identifier: AGPL-3.0-or-later
//! Safe dynamic FFI integration with `libheif.so.1` for HEIC/HEIF encoding and decoding.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::path::Path;
use std::sync::LazyLock;

use entropy_core::jobs::JobError;
use image::{DynamicImage, RgbaImage};

#[repr(C)]
struct HeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

impl HeifError {
    fn is_ok(&self) -> bool {
        self.code == 0
    }
}

impl std::fmt::Display for HeifError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_null() {
            write!(f, "heif error code {}", self.code)
        } else {
            // SAFETY: Message is null-terminated C string from libheif.
            let s = unsafe { CStr::from_ptr(self.message).to_string_lossy() };
            write!(f, "{s}")
        }
    }
}

const HEIF_COMPRESSION_HEVC: c_int = 1;
const HEIF_COLORSPACE_RGB: c_int = 1;
const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

type HeifContext = c_void;
type HeifImage = c_void;
type HeifEncoder = c_void;
type HeifImageHandle = c_void;

struct LibHeif {
    _handle: *mut c_void,
    ctx_alloc: unsafe extern "C" fn() -> *mut HeifContext,
    ctx_free: unsafe extern "C" fn(*mut HeifContext),
    ctx_get_encoder_for_format:
        unsafe extern "C" fn(*mut HeifContext, c_int, *mut *mut HeifEncoder) -> HeifError,
    enc_set_lossy_quality: unsafe extern "C" fn(*mut HeifEncoder, c_int) -> HeifError,
    enc_release: unsafe extern "C" fn(*mut HeifEncoder),
    img_create: unsafe extern "C" fn(c_int, c_int, c_int, c_int, *mut *mut HeifImage) -> HeifError,
    img_add_plane: unsafe extern "C" fn(*mut HeifImage, c_int, c_int, c_int, c_int) -> HeifError,
    img_get_plane: unsafe extern "C" fn(*mut HeifImage, c_int, *mut c_int) -> *mut u8,
    img_get_plane_ro: unsafe extern "C" fn(*const HeifImage, c_int, *mut c_int) -> *const u8,
    ctx_encode_image: unsafe extern "C" fn(
        *mut HeifContext,
        *const HeifImage,
        *mut HeifEncoder,
        *const c_void,
        *mut c_void,
    ) -> HeifError,
    ctx_write_to_file: unsafe extern "C" fn(*mut HeifContext, *const c_char) -> HeifError,
    ctx_read_from_file:
        unsafe extern "C" fn(*mut HeifContext, *const c_char, *const c_void) -> HeifError,
    ctx_get_primary_image_handle:
        unsafe extern "C" fn(*mut HeifContext, *mut *mut HeifImageHandle) -> HeifError,
    decode_image: unsafe extern "C" fn(
        *const HeifImageHandle,
        *mut *mut HeifImage,
        c_int,
        c_int,
        *const c_void,
    ) -> HeifError,
    handle_get_width: unsafe extern "C" fn(*const HeifImageHandle) -> c_int,
    handle_get_height: unsafe extern "C" fn(*const HeifImageHandle) -> c_int,
    handle_release: unsafe extern "C" fn(*mut HeifImageHandle),
    img_release: unsafe extern "C" fn(*mut HeifImage),
}

// SAFETY: All libheif functions are thread-safe and re-entrant across contexts.
unsafe impl Send for LibHeif {}
unsafe impl Sync for LibHeif {}
#[allow(clippy::missing_transmute_annotations)]
static LIBHEIF: LazyLock<Option<LibHeif>> = LazyLock::new(|| {
    // Attempt to load libheif.so.1 from standard search paths or private lib dirs
    for name in ["libheif.so.1", "libheif.so"] {
        let c_name = CString::new(name).ok()?;
        // SAFETY: Loading dynamic library handle with RTLD_NOW.
        let handle = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_NOW) };
        if !handle.is_null() {
            // SAFETY: Binding symbol addresses.
            unsafe {
                let load_sym = |sym: &[u8]| -> Option<*mut c_void> {
                    let s = CString::new(sym).ok()?;
                    let ptr = libc::dlsym(handle, s.as_ptr());
                    if ptr.is_null() { None } else { Some(ptr) }
                };

                let ctx_alloc = std::mem::transmute(load_sym(b"heif_context_alloc")?);
                let ctx_free = std::mem::transmute(load_sym(b"heif_context_free")?);
                let ctx_get_encoder_for_format =
                    std::mem::transmute(load_sym(b"heif_context_get_encoder_for_format")?);
                let enc_set_lossy_quality =
                    std::mem::transmute(load_sym(b"heif_encoder_set_lossy_quality")?);
                let enc_release = std::mem::transmute(load_sym(b"heif_encoder_release")?);
                let img_create = std::mem::transmute(load_sym(b"heif_image_create")?);
                let img_add_plane = std::mem::transmute(load_sym(b"heif_image_add_plane")?);
                let img_get_plane = std::mem::transmute(load_sym(b"heif_image_get_plane")?);
                let img_get_plane_ro =
                    std::mem::transmute(load_sym(b"heif_image_get_plane_readonly")?);
                let ctx_encode_image = std::mem::transmute(load_sym(b"heif_context_encode_image")?);
                let ctx_write_to_file =
                    std::mem::transmute(load_sym(b"heif_context_write_to_file")?);
                let ctx_read_from_file =
                    std::mem::transmute(load_sym(b"heif_context_read_from_file")?);
                let ctx_get_primary_image_handle =
                    std::mem::transmute(load_sym(b"heif_context_get_primary_image_handle")?);
                let decode_image = std::mem::transmute(load_sym(b"heif_decode_image")?);
                let handle_get_width =
                    std::mem::transmute(load_sym(b"heif_image_handle_get_width")?);
                let handle_get_height =
                    std::mem::transmute(load_sym(b"heif_image_handle_get_height")?);
                let handle_release = std::mem::transmute(load_sym(b"heif_image_handle_release")?);
                let img_release = std::mem::transmute(load_sym(b"heif_image_release")?);

                return Some(LibHeif {
                    _handle: handle,
                    ctx_alloc,
                    ctx_free,
                    ctx_get_encoder_for_format,
                    enc_set_lossy_quality,
                    enc_release,
                    img_create,
                    img_add_plane,
                    img_get_plane,
                    img_get_plane_ro,
                    ctx_encode_image,
                    ctx_write_to_file,
                    ctx_read_from_file,
                    ctx_get_primary_image_handle,
                    decode_image,
                    handle_get_width,
                    handle_get_height,
                    handle_release,
                    img_release,
                });
            }
        }
    }
    None
});

fn get_libheif() -> Option<&'static LibHeif> {
    LIBHEIF.as_ref()
}

/// Check whether libheif HEIC encode/decode support is available.
pub fn is_heif_supported() -> bool {
    get_libheif().is_some()
}

/// Encode RGBA pixel data to an HEIC image file with the requested quality.
pub fn encode_heic_file(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    dest: &Path,
) -> Result<(), JobError> {
    let lib = get_libheif().ok_or_else(|| JobError::EngineFailed {
        message: "libheif library not available for HEIC encoding".to_string(),
    })?;

    let path_str = dest.to_str().ok_or_else(|| JobError::EngineFailed {
        message: "destination path is not valid UTF-8".to_string(),
    })?;
    let c_dest = CString::new(path_str).map_err(|e| JobError::EngineFailed {
        message: format!("invalid destination path string: {e}"),
    })?;

    // SAFETY: Operating libheif context, encoder, and image structs safely under RAII boundaries.
    unsafe {
        let ctx = (lib.ctx_alloc)();
        if ctx.is_null() {
            return Err(JobError::EngineFailed {
                message: "failed to allocate heif_context".to_string(),
            });
        }

        let mut encoder: *mut HeifEncoder = std::ptr::null_mut();
        let enc_err = (lib.ctx_get_encoder_for_format)(ctx, HEIF_COMPRESSION_HEVC, &mut encoder);
        if !enc_err.is_ok() {
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("HEIC encoder error: {enc_err}"),
            });
        }

        (lib.enc_set_lossy_quality)(encoder, quality.clamp(1, 100) as c_int);

        let mut img: *mut HeifImage = std::ptr::null_mut();
        let img_err = (lib.img_create)(
            width as c_int,
            height as c_int,
            HEIF_COLORSPACE_RGB,
            HEIF_CHROMA_INTERLEAVED_RGBA,
            &mut img,
        );
        if !img_err.is_ok() {
            (lib.enc_release)(encoder);
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("HEIC image creation error: {img_err}"),
            });
        }

        let plane_err = (lib.img_add_plane)(
            img,
            HEIF_CHANNEL_INTERLEAVED,
            width as c_int,
            height as c_int,
            8,
        );
        if !plane_err.is_ok() {
            (lib.img_release)(img);
            (lib.enc_release)(encoder);
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("HEIC plane error: {plane_err}"),
            });
        }

        let mut stride: c_int = 0;
        let plane_ptr = (lib.img_get_plane)(img, HEIF_CHANNEL_INTERLEAVED, &mut stride);
        if plane_ptr.is_null() {
            (lib.img_release)(img);
            (lib.enc_release)(encoder);
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: "HEIC plane pointer was null".to_string(),
            });
        }

        let row_bytes = (width as usize) * 4;
        let stride_usize = stride as usize;
        for y in 0..(height as usize) {
            let src_offset = y * row_bytes;
            let dst_offset = y * stride_usize;
            if src_offset + row_bytes <= rgba.len() {
                std::ptr::copy_nonoverlapping(
                    rgba.as_ptr().add(src_offset),
                    plane_ptr.add(dst_offset),
                    row_bytes,
                );
            }
        }

        let encode_err =
            (lib.ctx_encode_image)(ctx, img, encoder, std::ptr::null(), std::ptr::null_mut());
        if !encode_err.is_ok() {
            (lib.img_release)(img);
            (lib.enc_release)(encoder);
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("HEIC encode error: {encode_err}"),
            });
        }

        let write_err = (lib.ctx_write_to_file)(ctx, c_dest.as_ptr());
        (lib.img_release)(img);
        (lib.enc_release)(encoder);
        (lib.ctx_free)(ctx);

        if !write_err.is_ok() {
            return Err(JobError::EngineFailed {
                message: format!("HEIC write error: {write_err}"),
            });
        }
    }

    Ok(())
}

/// Decode an HEIC/HEIF file into a standard [`DynamicImage`].
pub fn decode_heic_file(path: &Path) -> Result<DynamicImage, JobError> {
    let lib = get_libheif().ok_or_else(|| JobError::EngineFailed {
        message: "libheif library not available for HEIC decoding".to_string(),
    })?;

    let path_str = path.to_str().ok_or_else(|| JobError::EngineFailed {
        message: "HEIC input path is not valid UTF-8".to_string(),
    })?;
    let c_path = CString::new(path_str).map_err(|e| JobError::EngineFailed {
        message: format!("invalid input path string: {e}"),
    })?;

    // SAFETY: Invoking libheif decode functions and reading pixel buffers into owned Rust memory.
    unsafe {
        let ctx = (lib.ctx_alloc)();
        if ctx.is_null() {
            return Err(JobError::EngineFailed {
                message: "failed to allocate heif_context for decoding".to_string(),
            });
        }

        let read_err = (lib.ctx_read_from_file)(ctx, c_path.as_ptr(), std::ptr::null());
        if !read_err.is_ok() {
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("failed to read HEIC file: {read_err}"),
            });
        }

        let mut handle: *mut HeifImageHandle = std::ptr::null_mut();
        let handle_err = (lib.ctx_get_primary_image_handle)(ctx, &mut handle);
        if !handle_err.is_ok() {
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("failed to get HEIC primary handle: {handle_err}"),
            });
        }

        let width = (lib.handle_get_width)(handle);
        let height = (lib.handle_get_height)(handle);
        if width <= 0 || height <= 0 {
            (lib.handle_release)(handle);
            (lib.ctx_free)(ctx);
            return Err(JobError::ValidationFailed {
                message: format!("HEIC image has invalid dimensions: {width}x{height}"),
            });
        }

        let mut img: *mut HeifImage = std::ptr::null_mut();
        let decode_err = (lib.decode_image)(
            handle,
            &mut img,
            HEIF_COLORSPACE_RGB,
            HEIF_CHROMA_INTERLEAVED_RGBA,
            std::ptr::null(),
        );
        (lib.handle_release)(handle);

        if !decode_err.is_ok() {
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: format!("failed to decode HEIC pixels: {decode_err}"),
            });
        }

        let mut stride: c_int = 0;
        let plane_ptr = (lib.img_get_plane_ro)(img, HEIF_CHANNEL_INTERLEAVED, &mut stride);
        if plane_ptr.is_null() {
            (lib.img_release)(img);
            (lib.ctx_free)(ctx);
            return Err(JobError::EngineFailed {
                message: "HEIC plane pointer was null during decode".to_string(),
            });
        }

        let width_u32 = width as u32;
        let height_u32 = height as u32;
        let mut rgba_buffer = vec![0u8; (width_u32 as usize) * (height_u32 as usize) * 4];
        let row_bytes = (width_u32 as usize) * 4;
        let stride_usize = stride as usize;

        for y in 0..(height_u32 as usize) {
            let dst_offset = y * row_bytes;
            let src_offset = y * stride_usize;
            std::ptr::copy_nonoverlapping(
                plane_ptr.add(src_offset),
                rgba_buffer.as_mut_ptr().add(dst_offset),
                row_bytes,
            );
        }

        (lib.img_release)(img);
        (lib.ctx_free)(ctx);

        let rgba_image =
            RgbaImage::from_raw(width_u32, height_u32, rgba_buffer).ok_or_else(|| {
                JobError::EngineFailed {
                    message: "failed to construct RgbaImage from decoded HEIC buffer".to_string(),
                }
            })?;

        Ok(DynamicImage::ImageRgba8(rgba_image))
    }
}
