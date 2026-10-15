# Images

![Image preview modes](./assets/images.png)

h5v renders datasets inline as images when they match the HDF5 image convention or qualify for automatic encoded-image detection.

For the full subclass and shape rules, see [Image conventions](./image-conventions.md).

## Terminal support

Image previews work best in terminals with a full graphics protocol. Kitty is the strongest target.

- Kitty graphics protocol: <https://sw.kovidgoyal.net/kitty/graphics-protocol/>
- ratatui-image backend support: <https://github.com/ratatui/ratatui-image>
- ratatui-image terminal screenshot matrix: <https://benjajaja.github.io/ratatui-image-screenshots/>

## Raw JPEG and PNG payloads

h5v supports raw encoded image payloads stored as:

- `u8` byte streams
- variable-length arrays of `u8`

One-dimensional datasets with these types are also previewed automatically when their names end in `.jpg`, `.jpeg`, `.png`, `.gif`, `.webp`, `.bmp`, `.tif`, or `.tiff` (case-insensitive). The actual format is detected from the bytes, not the extension. Explicit image metadata and nonblank `HIGHLIGHT` attributes take precedence.

Encoded payloads are limited to 64 MiB before image decoding, with a 256 MiB limit per native or RGBA8 image buffer. For variable-length arrays, the input limit is best-effort: HDF5 can allocate and read the entire selected frame before its size can be checked. Oversized frames are rejected before copying their bytes or decoding the image, but the initial HDF5 allocation is not bounded by this check. Decoder scratch space, renderer allocations, and cached buffers also mean these limits are not a total process-memory ceiling. Each encoded payload shows only its first still frame or page; animations are not played. Previews decode bytes stored in the dataset, not filenames or external image files.

If an image cannot be read or decoded, or exceeds a safety limit, the preview shows the reason and the normal data preview instead. Use Matrix mode to inspect the stored values, including single-frame variable-length byte-array images. Bad frames do not prevent moving to other images in a stack. Failed images are not retried on every redraw; reload the file or edit its metadata to retry.

## Multi-frame image datasets

Image navigation works for multi-frame data as well:

- grayscale and truecolor image stacks can use the leading dimension as a frame axis
- raw JPEG and PNG payloads can be stored as variable-length byte arrays
- frame movement is clamped to the available range

## Viewport behavior

For very wide or tall datasets, h5v switches to a windowed viewport. The HUD shows:

- the currently visible row or column range
- total coverage percentage
- how many rows or columns are visible
- how far each arrow-key press pans the viewport

Try `/images/truecolor_rgb` and `/images/wide_grayscale` in the bundled example file.

## Related chapters

- [Image conventions](./image-conventions.md)
- [Preview types](./previews.md)
- [Troubleshooting and limits](./troubleshooting.md)
