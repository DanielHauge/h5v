use super::{ImageType, ImageWindowAxis, ImageWindowState, InterlaceMode};
use hdf5_metno::{types::VarLenArray, Dataset, Datatype};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::{Cursor, Read, Seek, SeekFrom};

const ENCODED_LIMIT: u64 = 64 * 1024 * 1024;
const DECODED_LIMIT: u64 = 256 * 1024 * 1024;

fn check_encoded_size(size: u64, limit: u64) -> Result<(), String> {
    if size > limit {
        Err(format!(
            "Encoded image exceeds the {limit}-byte input limit"
        ))
    } else {
        Ok(())
    }
}

// ByteReader's seek uses the dataset extent, without reading its contents.
pub(super) fn decode_reader(reader: impl Read + Seek) -> Result<DynamicImage, String> {
    let bytes = read_sized(reader, ENCODED_LIMIT)?;
    decode_bytes(&bytes)
}

fn read_sized(mut reader: impl Read + Seek, limit: u64) -> Result<Vec<u8>, String> {
    let start = reader.stream_position().map_err(|e| e.to_string())?;
    let end = reader.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let length = end.checked_sub(start).ok_or("Invalid image input extent")?;
    check_encoded_size(length, limit)?;
    let length = usize::try_from(length).map_err(|_| "Image input length exceeds address space")?;
    reader
        .seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|e| e.to_string())?;
    bytes.resize(length, 0);
    reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    // Detect a growing or inconsistent reader without growing the input buffer.
    if reader.read(&mut [0u8; 1]).map_err(|e| e.to_string())? != 0 {
        return Err("Image input length changed while reading".into());
    }
    Ok(bytes)
}

fn check_output_size(width: u64, height: u64, native_bytes: u64) -> Result<(), String> {
    let rgba_bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("Image dimensions overflow the decoded image budget")?;
    if width == 0 || height == 0 || width > u32::MAX as u64 || height > u32::MAX as u64 {
        return Err("Invalid image dimensions".into());
    }
    if native_bytes > DECODED_LIMIT || rgba_bytes > DECODED_LIMIT {
        return Err("Image exceeds the 256 MiB native/RGBA8 output limit".into());
    }
    Ok(())
}

pub(super) fn decode_bytes(bytes: &[u8]) -> Result<DynamicImage, String> {
    check_encoded_size(bytes.len() as u64, ENCODED_LIMIT)?;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    if !matches!(
        reader.format(),
        Some(
            ImageFormat::Jpeg
                | ImageFormat::Png
                | ImageFormat::Gif
                | ImageFormat::WebP
                | ImageFormat::Bmp
                | ImageFormat::Tiff
        )
    ) {
        return Err(
            "Unsupported encoded image format (expected JPEG, PNG, GIF, WebP, BMP or TIFF)".into(),
        );
    }
    // Pass limits before construction, particularly for PNG. max_alloc is codec
    // scratch guidance, not a strict bound on total process memory.
    let mut limits = Limits::default();
    limits.max_alloc = Some(DECODED_LIMIT);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (width, height) = decoder.dimensions();
    let native_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(u64::from(decoder.color_type().bytes_per_pixel())))
        .ok_or("Native image size overflow")?;
    check_output_size(u64::from(width), u64::from(height), native_bytes)?;
    check_output_size(u64::from(width), u64::from(height), decoder.total_bytes())?;
    limits
        .reserve(decoder.total_bytes())
        .map_err(|e| e.to_string())?;
    decoder.set_limits(limits).map_err(|e| e.to_string())?;
    // Deliberately decode the default still image only, never collect animation
    // frames or advance to another TIFF page.
    DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())
}

pub(super) fn read_vlen_frame(dataset: &Dataset, frame: i32) -> Result<Vec<u8>, String> {
    read_vlen_frame_with_limit(dataset, frame, ENCODED_LIMIT)
}

fn read_vlen_frame_with_limit(
    dataset: &Dataset,
    frame: i32,
    limit: u64,
) -> Result<Vec<u8>, String> {
    // Keep validation and the selected read under the same HDF5 recursive lock.
    // This limit is best-effort: HDF5 can allocate/read the entire frame before
    // returning it. Check its length before an additional copy or image decode;
    // neither a size query nor custom allocation callbacks prevent that initial
    // internal allocation, so this is not a hard memory guarantee.
    hdf5_metno::sync::sync(|| {
        let shape = dataset.shape();
        let frame = usize::try_from(frame).map_err(|_| "Invalid negative image frame index")?;
        if shape.len() != 1 || frame >= shape[0] {
            return Err("Varlen image frame index or dataset shape is invalid".into());
        }
        let dtype = dataset.dtype().map_err(|e| e.to_string())?;
        let memory_type = Datatype::from_type::<VarLenArray<u8>>().map_err(|e| e.to_string())?;
        if dtype != memory_type {
            return Err("Expected a variable-length array of image bytes".into());
        }
        let selection = hdf5_metno::Selection::from(frame..frame + 1);
        let values = dataset
            .read_slice_1d::<VarLenArray<u8>, _>(selection)
            .map_err(|e| e.to_string())?;
        let bytes = values
            .first()
            .ok_or("Varlen image selection returned no data")?
            .as_slice();
        check_encoded_size(bytes.len() as u64, limit)?;
        Ok(bytes.to_vec())
    })
}

pub(super) fn raw_selection_dimensions(
    shape: &[usize],
    image_type: &ImageType,
    frame: i32,
    window: Option<&ImageWindowState>,
    source_element_bytes: usize,
) -> Result<(u32, u32), String> {
    let (mut height, mut width, channels, frames) = match (image_type, shape) {
        (ImageType::Bitmap, [h, w]) | (ImageType::Grayscale, [h, w]) => (*h, *w, 1, None),
        (ImageType::Grayscale, [n, h, w]) => (*h, *w, 1, Some(*n)),
        (ImageType::Grayscale, [n, h, w, c]) if *c > 0 => (*h, *w, 1, Some(*n)),
        (ImageType::Truecolor(InterlaceMode::Pixel), [h, w, c]) if *c >= 3 => (*h, *w, *c, None),
        (ImageType::Truecolor(InterlaceMode::Pixel), [n, h, w, c]) if *c >= 3 => {
            (*h, *w, *c, Some(*n))
        }
        (ImageType::Truecolor(InterlaceMode::Plane), [c, h, w]) if *c >= 3 => (*h, *w, *c, None),
        (ImageType::Truecolor(InterlaceMode::Plane), [n, c, h, w]) if *c >= 3 => {
            (*h, *w, *c, Some(*n))
        }
        _ => return Err("Unsupported raw image type or shape".into()),
    };
    if let Some(frames) = frames {
        if usize::try_from(frame).map_or(true, |frame| frame >= frames) {
            return Err("Raw image frame index is out of bounds".into());
        }
    }
    if let Some(window) = window {
        let dimension = match window.axis {
            ImageWindowAxis::Cols => &mut width,
            ImageWindowAxis::Rows => &mut height,
        };
        let end = window
            .start
            .checked_add(window.len)
            .ok_or("Image window overflow")?;
        if window.len == 0 || end > *dimension || end > isize::MAX as usize {
            return Err("Raw image window is out of bounds".into());
        }
        *dimension = window.len;
    }
    let source_bytes = (width as u64)
        .checked_mul(height as u64)
        .and_then(|n| n.checked_mul(channels as u64))
        .and_then(|n| n.checked_mul(source_element_bytes as u64))
        .ok_or("Raw image source size overflow")?;
    if source_element_bytes == 0 {
        return Err("Invalid raw image element size".into());
    }
    // The native source read includes every selected channel and u16 element;
    // RGBA8 covers all current raw rendering outputs and clipboard expansion.
    check_output_size(width as u64, height as u64, source_bytes)?;
    Ok((width as u32, height as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Frame, ImageBuffer, Rgb, Rgba};
    use ndarray::s;

    fn rgb_image() -> DynamicImage {
        DynamicImage::ImageRgb8(ImageBuffer::from_pixel(2, 3, Rgb([255, 0, 0])))
    }

    #[test]
    fn sniffs_all_allowed_formats_without_a_suffix() {
        for format in [
            ImageFormat::Jpeg,
            ImageFormat::Png,
            ImageFormat::Gif,
            ImageFormat::WebP,
            ImageFormat::Bmp,
            ImageFormat::Tiff,
        ] {
            let mut bytes = Cursor::new(Vec::new());
            rgb_image().write_to(&mut bytes, format).unwrap();
            let decoded =
                decode_bytes(bytes.get_ref()).unwrap_or_else(|e| panic!("{format:?}: {e}"));
            assert_eq!((decoded.width(), decoded.height()), (2, 3));
            assert_eq!(
                decode_reader(Cursor::new(bytes.into_inner()))
                    .unwrap()
                    .width(),
                2
            );
        }
    }

    #[test]
    fn rejects_corrupt_and_non_allowlisted_images() {
        for bytes in [
            &b""[..],
            &b"not an image"[..],
            &b"\x89PNG\r\n\x1a\n"[..],
            &b"GIF89a"[..],
            &b"P6\n1 1\n255\n\xff\0\0"[..],
        ] {
            assert!(decode_bytes(bytes).is_err());
        }
    }

    #[test]
    fn gif_uses_only_first_frame() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for color in [Rgba([255, 0, 0, 255]), Rgba([0, 255, 0, 255])] {
                encoder
                    .encode_frame(Frame::new(ImageBuffer::from_pixel(1, 1, color)))
                    .unwrap();
            }
        }
        assert_eq!(
            decode_bytes(&bytes).unwrap().to_rgba8().get_pixel(0, 0).0,
            [255, 0, 0, 255]
        );
    }

    #[test]
    fn tiff_uses_only_first_page() {
        // Two baseline uncompressed RGB IFDs, red 1x1 then green 2x1.
        let mut bytes = vec![0u8; 282];
        bytes[..8].copy_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
        for (ifd, bits, pixels, width, next) in [
            (8usize, 134u32, 140u32, 1u32, 144u32),
            (144, 270, 276, 2, 0),
        ] {
            bytes[ifd..ifd + 2].copy_from_slice(&10u16.to_le_bytes());
            let entries = [
                (256u16, 4u16, 1u32, width),
                (257, 4, 1, 1),
                (258, 3, 3, bits),
                (259, 3, 1, 1),
                (262, 3, 1, 2),
                (273, 4, 1, pixels),
                (277, 3, 1, 3),
                (278, 4, 1, 1),
                (279, 4, 1, width * 3),
                (284, 3, 1, 1),
            ];
            for (i, (tag, kind, count, value)) in entries.into_iter().enumerate() {
                let start = ifd + 2 + i * 12;
                bytes[start..start + 2].copy_from_slice(&tag.to_le_bytes());
                bytes[start + 2..start + 4].copy_from_slice(&kind.to_le_bytes());
                bytes[start + 4..start + 8].copy_from_slice(&count.to_le_bytes());
                bytes[start + 8..start + 12].copy_from_slice(&value.to_le_bytes());
            }
            bytes[ifd + 122..ifd + 126].copy_from_slice(&next.to_le_bytes());
            bytes[bits as usize..bits as usize + 6].copy_from_slice(&[8, 0, 8, 0, 8, 0]);
        }
        bytes[140..143].copy_from_slice(&[255, 0, 0]);
        bytes[276..282].copy_from_slice(&[0, 255, 0, 0, 255, 0]);
        let decoded = decode_bytes(&bytes).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (1, 1));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0]);
    }

    #[test]
    fn png_preserves_native_u16_output() {
        let image =
            DynamicImage::ImageLuma16(ImageBuffer::from_pixel(1, 1, image::Luma([12345u16])));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        let decoded = decode_bytes(bytes.get_ref()).unwrap();
        assert_eq!(decoded.color(), image::ColorType::L16);
        assert_eq!(decoded.to_luma16().get_pixel(0, 0).0, [12345]);
    }

    #[test]
    fn png_rejects_oversized_declared_output_without_pixel_data() {
        let mut output = Cursor::new(Vec::new());
        rgb_image().write_to(&mut output, ImageFormat::Png).unwrap();
        let mut bytes = output.into_inner();
        bytes[16..20].copy_from_slice(&10000u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&10000u32.to_be_bytes());
        // Repair the IHDR CRC so the dimensions, not malformed metadata, are
        // what cause rejection. The tiny original pixel stream is unchanged.
        let mut crc = u32::MAX;
        for byte in &bytes[12..29] {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320u32 & 0u32.wrapping_sub(crc & 1));
            }
        }
        bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
        let error = decode_bytes(&bytes).unwrap_err();
        assert!(error.contains("output limit"), "{error}");
    }

    #[test]
    fn input_cap_is_inclusive_and_buffer_does_not_grow_past_extent() {
        assert!(check_encoded_size(ENCODED_LIMIT, ENCODED_LIMIT).is_ok());
        assert!(check_encoded_size(ENCODED_LIMIT + 1, ENCODED_LIMIT).is_err());
        let bytes = read_sized(Cursor::new(vec![1; 7]), 7).unwrap();
        assert_eq!(bytes, [1; 7]);
        assert_eq!(bytes.capacity(), 7);
        assert!(read_sized(Cursor::new(Vec::<u8>::new()), 0)
            .unwrap()
            .is_empty());
        let mut reader = Cursor::new(vec![1, 2, 3, 4]);
        reader.set_position(2);
        assert_eq!(read_sized(reader, 2).unwrap(), [3, 4]);
    }

    struct ExtentReader {
        inner: Cursor<Vec<u8>>,
        extent: u64,
        reads: usize,
    }

    impl Read for ExtentReader {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            self.inner.read(bytes)
        }
    }

    impl Seek for ExtentReader {
        fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
            match from {
                SeekFrom::End(0) => self.inner.seek(SeekFrom::Start(self.extent)),
                _ => self.inner.seek(from),
            }
        }
    }

    #[test]
    fn input_extent_is_validated_before_reads() {
        let mut reader = ExtentReader {
            inner: Cursor::new(vec![0; 5]),
            extent: 5,
            reads: 0,
        };
        assert!(read_sized(&mut reader, 4)
            .unwrap_err()
            .contains("input limit"));
        assert_eq!(reader.reads, 0);
        reader.inner.set_position(6);
        assert!(read_sized(&mut reader, 5).unwrap_err().contains("extent"));
        assert_eq!(reader.reads, 0);
    }

    #[test]
    fn inconsistent_input_extents_fail_without_appending_bytes() {
        let mut short = ExtentReader {
            inner: Cursor::new(vec![0; 3]),
            extent: 4,
            reads: 0,
        };
        assert!(read_sized(&mut short, 4).is_err());
        let mut growing = ExtentReader {
            inner: Cursor::new(vec![0; 5]),
            extent: 4,
            reads: 0,
        };
        assert!(read_sized(&mut growing, 4).unwrap_err().contains("changed"));
        assert_eq!(growing.inner.position(), 5);
    }

    #[test]
    fn native_and_rgba_budgets_include_u16_and_overflow() {
        let pixels = DECODED_LIMIT / 4;
        assert!(check_output_size(pixels, 1, pixels).is_ok());
        assert!(check_output_size(pixels + 1, 1, pixels + 1).is_err());
        assert!(check_output_size(4096, 8192, 4096 * 8192 * 8).is_ok());
        assert!(check_output_size(4096, 8193, 4096 * 8193 * 8).is_err());
        assert!(check_output_size(u64::MAX, u64::MAX, 0).is_err());
        assert!(check_output_size(0, 1, 0).is_err());
    }

    fn window(axis: ImageWindowAxis, start: usize, len: usize) -> ImageWindowState {
        ImageWindowState {
            ds_path: String::new(),
            axis,
            start,
            len,
            total: 10000,
        }
    }

    #[test]
    fn raw_budgets_use_selected_frame_window_channels_and_element_size() {
        assert!(raw_selection_dimensions(&[10000, 10000], &ImageType::Bitmap, 0, None, 1).is_err());
        let cols = window(ImageWindowAxis::Cols, 100, 128);
        assert_eq!(
            raw_selection_dimensions(&[10000, 10000], &ImageType::Grayscale, 0, Some(&cols), 2)
                .unwrap(),
            (128, 10000)
        );
        assert_eq!(
            raw_selection_dimensions(
                &[1000, 10000, 10000, 50],
                &ImageType::Grayscale,
                999,
                Some(&cols),
                2
            )
            .unwrap(),
            (128, 10000)
        );
        assert!(raw_selection_dimensions(
            &[1000, 10000, 10000],
            &ImageType::Grayscale,
            1000,
            Some(&cols),
            1
        )
        .is_err());
        assert!(raw_selection_dimensions(
            &[1000, 10000, 10000],
            &ImageType::Grayscale,
            -1,
            Some(&cols),
            1
        )
        .is_err());
        let pixel = ImageType::Truecolor(InterlaceMode::Pixel);
        assert!(raw_selection_dimensions(&[8192, 8192, 3], &pixel, 0, None, 1).is_ok());
        assert!(raw_selection_dimensions(&[8192, 8192, 3], &pixel, 0, None, 2).is_err());
        assert!(raw_selection_dimensions(&[8192, 8192, 5], &pixel, 0, None, 1).is_err());
        assert!(raw_selection_dimensions(&[1, 1, 2], &pixel, 0, None, 1).is_err());
        assert_eq!(
            raw_selection_dimensions(
                &[3, 10000, 10000],
                &ImageType::Truecolor(InterlaceMode::Plane),
                0,
                Some(&cols),
                1
            )
            .unwrap(),
            (128, 10000)
        );
        assert!(raw_selection_dimensions(
            &[10000, 10000],
            &ImageType::Bitmap,
            0,
            Some(&window(ImageWindowAxis::Rows, usize::MAX, 2)),
            1
        )
        .is_err());
        assert!(raw_selection_dimensions(&[1], &ImageType::InferredEncoded, 0, None, 1).is_err());
    }

    #[test]
    fn hdf5_byte_reader_checks_extent_before_reading_sparse_payload() {
        let dir = tempfile::tempdir().unwrap();
        let file = hdf5_metno::File::create(dir.path().join("images.h5")).unwrap();
        // Chunked, unwritten dataset: huge logical extent, no giant fixture allocation.
        let dataset = file
            .new_dataset::<u8>()
            .shape((ENCODED_LIMIT as usize + 1,))
            .chunk((1024,))
            .create("encoded")
            .unwrap();
        let reader = dataset.as_byte_reader().unwrap();
        let error = decode_reader(reader).unwrap_err();
        assert!(error.contains("input limit"), "{error}");
    }

    #[test]
    fn hdf5_raw_window_is_bounded_independently_of_dataset_extent() {
        let dir = tempfile::tempdir().unwrap();
        let file = hdf5_metno::File::create(dir.path().join("raw.h5")).unwrap();
        let dataset = file
            .new_dataset::<u16>()
            .shape((10000, 10000))
            .chunk((100, 100))
            .create("raw")
            .unwrap();
        let dtype = dataset.dtype().unwrap();
        assert!(raw_selection_dimensions(
            &dataset.shape(),
            &ImageType::Grayscale,
            0,
            None,
            dtype.size()
        )
        .is_err());
        let cols = window(ImageWindowAxis::Cols, 100, 1);
        assert_eq!(
            raw_selection_dimensions(
                &dataset.shape(),
                &ImageType::Grayscale,
                0,
                Some(&cols),
                dtype.size()
            )
            .unwrap(),
            (1, 10000)
        );
        let selected = dataset.read_slice_2d::<u16, _>(s![.., 100..101]).unwrap();
        assert_eq!(selected.len(), 10000);
    }

    #[test]
    fn hdf5_vlen_best_effort_selected_frame_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = hdf5_metno::File::create(dir.path().join("frames.h5")).unwrap();
        let frames = [
            VarLenArray::from_slice(&[1u8, 2, 3, 4]),
            VarLenArray::from_slice(&[1u8, 2, 3, 4, 5]),
        ];
        let dataset = file
            .new_dataset_builder()
            .with_data(&frames)
            .create("frames")
            .unwrap();
        assert_eq!(
            read_vlen_frame_with_limit(&dataset, 0, 4).unwrap(),
            [1, 2, 3, 4]
        );
        let error = read_vlen_frame_with_limit(&dataset, 1, 4).unwrap_err();
        assert!(error.contains("input limit"), "{error}");
        assert!(read_vlen_frame_with_limit(&dataset, -1, 4).is_err());
        assert!(read_vlen_frame_with_limit(&dataset, 2, 4).is_err());
        let invalid = file
            .new_dataset_builder()
            .with_data(&[VarLenArray::from_slice(&[1u16])])
            .create("not_bytes")
            .unwrap();
        assert!(read_vlen_frame_with_limit(&invalid, 0, 4).is_err());
    }
}
