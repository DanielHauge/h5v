use std::io;

use plotters::prelude::BitMapBackend;
use plotters_backend::{
    rasterizer, BackendColor, BackendCoord, BackendStyle, DrawingBackend, DrawingErrorKind,
};

type BitmapError = <BitMapBackend<'static> as DrawingBackend>::ErrorType;
type DrawResult = Result<(), DrawingErrorKind<BitmapError>>;

pub(super) struct PreviewBitmap<'a> {
    bitmap: BitMapBackend<'a>,
    is_cancelled: &'a dyn Fn() -> bool,
}

impl<'a> PreviewBitmap<'a> {
    pub(super) fn new(
        buffer: &'a mut [u8],
        size: (u32, u32),
        is_cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            bitmap: BitMapBackend::with_buffer(buffer, size),
            is_cancelled,
        }
    }

    fn check_cancelled(&self) -> DrawResult {
        if (self.is_cancelled)() {
            return Err(DrawingErrorKind::DrawingError(BitmapError::IOError(
                io::Error::new(io::ErrorKind::Interrupted, "preview drawing cancelled"),
            )));
        }
        Ok(())
    }
}

impl DrawingBackend for PreviewBitmap<'_> {
    type ErrorType = BitmapError;

    fn get_size(&self) -> (u32, u32) {
        self.bitmap.get_size()
    }

    fn ensure_prepared(&mut self) -> DrawResult {
        self.check_cancelled()?;
        self.bitmap.ensure_prepared()
    }

    fn present(&mut self) -> DrawResult {
        self.check_cancelled()?;
        self.bitmap.present()
    }

    fn draw_pixel(&mut self, point: BackendCoord, color: BackendColor) -> DrawResult {
        self.check_cancelled()?;
        self.bitmap.draw_pixel(point, color)
    }

    fn draw_line<S: BackendStyle>(
        &mut self,
        from: BackendCoord,
        to: BackendCoord,
        style: &S,
    ) -> DrawResult {
        self.check_cancelled()?;
        self.bitmap.draw_line(from, to, style)
    }

    fn draw_rect<S: BackendStyle>(
        &mut self,
        upper_left: BackendCoord,
        bottom_right: BackendCoord,
        style: &S,
        fill: bool,
    ) -> DrawResult {
        self.check_cancelled()?;
        self.bitmap.draw_rect(upper_left, bottom_right, style, fill)
    }

    fn blit_bitmap(&mut self, pos: BackendCoord, size: (u32, u32), src: &[u8]) -> DrawResult {
        self.check_cancelled()?;
        self.bitmap.blit_bitmap(pos, size, src)
    }

    fn draw_path<S: BackendStyle, I: IntoIterator<Item = BackendCoord>>(
        &mut self,
        path: I,
        style: &S,
    ) -> DrawResult {
        self.check_cancelled()?;
        if style.color().alpha == 0.0 {
            return Ok(());
        }

        let mut path = path.into_iter();
        if style.stroke_width() == 1 {
            if let Some(mut from) = path.next() {
                for to in path {
                    self.draw_line(from, to, style)?;
                    from = to;
                }
            }
            return Ok(());
        }

        // Keep the full path for Plotters' joins and alpha blending. Only its
        // input collection is changed; polygonization and rasterization are not.
        let mut points = Vec::with_capacity(path.size_hint().0);
        for (index, point) in path.enumerate() {
            if index % 1024 == 0 {
                self.check_cancelled()?;
            }
            points.push(point);
        }
        self.check_cancelled()?;
        let polygon = rasterizer::polygonize(&points, style.stroke_width());
        self.fill_polygon(polygon, &style.color())
    }

    fn fill_polygon<S: BackendStyle, I: IntoIterator<Item = BackendCoord>>(
        &mut self,
        vertices: I,
        style: &S,
    ) -> DrawResult {
        // Catch cancellation during polygonization before starting the edge sort.
        self.check_cancelled()?;
        let vertices: Vec<_> = vertices.into_iter().collect();
        self.check_cancelled()?;
        rasterizer::fill_polygon(self, &vertices, style)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use plotters::prelude::*;

    use super::{io, BitmapError, DrawResult, DrawingErrorKind, PreviewBitmap};

    const SIZE: (u32, u32) = (160, 128);
    const BUFFER_LEN: usize = (SIZE.0 * SIZE.1 * 3) as usize;

    fn draw_sample(backend: impl DrawingBackend) {
        let root = backend.into_drawing_area();
        root.fill(&WHITE).unwrap();
        root.draw(&Rectangle::new(
            [(3, 4), (121, 89)],
            BLUE.mix(0.35).filled(),
        ))
        .unwrap();
        root.draw(&Rectangle::new(
            [(9, 10), (146, 110)],
            BLACK.mix(0.65).stroke_width(3),
        ))
        .unwrap();
        root.draw(&PathElement::new(
            [(7, 16), (143, 16), (143, 88), (114, 97)],
            GREEN.mix(0.5),
        ))
        .unwrap();
        root.draw(&PathElement::new(
            [(12, 50), (67, 44), (67, 44), (34, 22), (145, 50), (12, 50)],
            RED.mix(0.55).stroke_width(5),
        ))
        .unwrap();
        root.draw(&PathElement::new(
            [(53, 10), (64, 14), (55, 114), (51, 56)],
            BLUE.stroke_width(3),
        ))
        .unwrap();
        root.draw(&Circle::new((80, 94), 7, BLACK.mix(0.6).filled()))
            .unwrap();
        root.draw(&Text::new(
            "Preview −12.5",
            (24, 100),
            ("sans-serif", 16).into_font().color(&BLACK.mix(0.8)),
        ))
        .unwrap();
        root.present().unwrap();
    }

    #[test]
    fn draws_the_same_image_as_the_bitmap_backend() {
        let mut reference = vec![0; BUFFER_LEN];
        draw_sample(BitMapBackend::with_buffer(&mut reference, SIZE));
        assert!(reference.iter().any(|&channel| channel != 255));

        let mut actual = vec![0; BUFFER_LEN];
        draw_sample(PreviewBitmap::new(&mut actual, SIZE, &|| false));
        assert_eq!(actual, reference);
    }

    fn assert_interrupted(result: DrawResult) {
        assert!(matches!(
            result,
            Err(DrawingErrorKind::DrawingError(BitmapError::IOError(error)))
                if error.kind() == io::ErrorKind::Interrupted
        ));
    }

    #[test]
    fn interrupts_collection_of_a_thick_path() {
        let mut pixels = vec![0; BUFFER_LEN];
        let consumed = Cell::new(0);
        let is_cancelled = || consumed.get() >= 2048;
        let points = (0..100_000).map(|index| {
            consumed.set(consumed.get() + 1);
            (index % 150, 20 + index % 2 * 90)
        });

        let mut bitmap = PreviewBitmap::new(&mut pixels, SIZE, &is_cancelled);
        assert_interrupted(bitmap.draw_path(points, &WHITE.stroke_width(3)));
        drop(bitmap);

        assert!((2048..=3072).contains(&consumed.get()));
        assert!(pixels.iter().all(|&channel| channel == 0));
    }

    #[test]
    fn interrupts_a_thick_path_during_rasterization() {
        const POINTS: i32 = 4096;
        let mut pixels = vec![0; BUFFER_LEN];
        let consumed = Cell::new(0);
        let raster_polls = Cell::new(0);
        let is_cancelled = || {
            if consumed.get() != POINTS {
                return false;
            }
            raster_polls.set(raster_polls.get() + 1);
            raster_polls.get() >= 128
        };
        let points = (0..POINTS).map(|index| {
            consumed.set(index + 1);
            let row = index / 121;
            let column = index % 121;
            let x = if row % 2 == 0 {
                20 + column
            } else {
                140 - column
            };
            (x, 15 + row * 3)
        });

        let mut bitmap = PreviewBitmap::new(&mut pixels, SIZE, &is_cancelled);
        assert_interrupted(bitmap.draw_path(points, &WHITE.mix(0.75).stroke_width(3)));
        drop(bitmap);

        assert_eq!(consumed.get(), POINTS);
        assert!(pixels.iter().any(|&channel| channel != 0));
    }
}
