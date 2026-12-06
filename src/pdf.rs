//! PDF pages rendered to pixels, on a thread of their own so a slow page
//! never holds up the window.

use std::sync::Arc;
use std::sync::mpsc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// One rendered page, as a PNG (what an image view shows).
pub struct Page {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// The most pixels a page is rendered to, on its longest side and in all:
/// a very long or wide page is drawn smaller instead of taking gigabytes
/// (and past 65535 pixels a side, being cut off).
const MAX_SIDE: f32 = 8192.0;
const MAX_PIXELS: f32 = 32.0 * 1024.0 * 1024.0;

/// `scale`, lowered as far as a `width` by `height` point page needs to
/// stay within `MAX_SIDE` and `MAX_PIXELS`.
fn capped_scale(width: f32, height: f32, scale: f32) -> f32 {
    let (width, height) = (width.max(1.0), height.max(1.0));
    scale
        .min(MAX_SIDE / width)
        .min(MAX_SIDE / height)
        .min((MAX_PIXELS / (width * height)).sqrt())
}

/// An open PDF. Pages are rendered on request and arrive on `rendered`.
pub struct Document {
    /// Each page's size in points.
    pub pages: Vec<(f32, f32)>,
    requests: mpsc::Sender<(usize, f32)>,
    pub rendered: async_channel::Receiver<Page>,
}

impl Document {
    /// Parses `bytes`; blocks until the page list is known.
    pub fn open(bytes: Vec<u8>) -> Result<Self, String> {
        let (requests, incoming) = mpsc::channel::<(usize, f32)>();
        let (send_page, rendered) = async_channel::unbounded();
        let (send_pages, pages) = mpsc::channel();
        std::thread::Builder::new()
            .name("PDF pages".into())
            .spawn(move || {
                let pdf = match Pdf::new(Arc::new(bytes)) {
                    Ok(pdf) => pdf,
                    Err(err) => {
                        send_pages
                            .send(Err(format!("Could not read this PDF ({err:?}).")))
                            .ok();
                        return;
                    }
                };
                let sizes = pdf
                    .pages()
                    .iter()
                    .map(|page| page.render_dimensions())
                    .collect();
                send_pages.send(Ok(sizes)).ok();
                let cache = RenderCache::new();
                let interpreter = InterpreterSettings::default();
                let settings = RenderSettings::default();
                while let Ok((index, scale)) = incoming.recv() {
                    let Some(page) = pdf.pages().get(index) else {
                        continue;
                    };
                    let (width, height) = page.render_dimensions();
                    let scale = capped_scale(width, height, scale);
                    let pixmap = hayro::render(
                        page,
                        &cache,
                        &interpreter,
                        &settings,
                        &PixmapSettings {
                            x_scale: scale,
                            y_scale: scale,
                            bg_color: WHITE,
                        },
                    );
                    let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
                    // Opaque white underneath, so premultiplied is plain RGBA.
                    let rgba: Vec<u8> = pixmap
                        .data()
                        .iter()
                        .flat_map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a])
                        .collect();
                    let page = Page {
                        index,
                        width,
                        height,
                        png: encode_png(&rgba, width, height),
                    };
                    if send_page.send_blocking(page).is_err() {
                        break;
                    }
                }
            })
            .map_err(|err| err.to_string())?;
        let pages = pages
            .recv()
            .map_err(|_| "The PDF reader stopped unexpectedly.".to_string())??;
        Ok(Self {
            pages,
            requests,
            rendered,
        })
    }

    /// Asks for page `index` at `scale` pixels per point.
    pub fn request(&self, index: usize, scale: f32) {
        self.requests.send((index, scale)).ok();
    }
}

/// `rgba` as a PNG, quickly: pages are shown once and let go.
fn encode_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    use image::ImageEncoder as _;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .ok();
    png
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A one-page PDF with a black square, written by hand.
    pub(crate) fn tiny_pdf() -> Vec<u8> {
        let content = "0 0 0 rg 10 10 30 30 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 50 40] /Contents 4 0 R >>".to_string(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (ix, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", ix + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        pdf.into_bytes()
    }

    #[test]
    fn huge_pages_are_rendered_smaller() {
        // A letter page keeps its scale.
        assert_eq!(capped_scale(612.0, 792.0, 4.0), 4.0);
        // A long receipt, a wide banner and a huge poster do not.
        for (width, height) in [(600.0, 100_000.0), (100_000.0, 600.0), (14_400.0, 14_400.0)] {
            let scale = capped_scale(width, height, 4.0);
            let (w, h) = (width * scale, height * scale);
            assert!(w <= MAX_SIDE && h <= MAX_SIDE, "{w}x{h}");
            assert!(w * h <= MAX_PIXELS * 1.001, "{w}x{h}");
        }
        assert!(capped_scale(0.0, 0.0, 2.0).is_finite());
    }

    #[test]
    fn renders_pages_on_request() {
        let document = Document::open(tiny_pdf()).unwrap();
        assert_eq!(document.pages, [(50., 40.)]);
        document.request(0, 2.);
        let page = document.rendered.recv_blocking().unwrap();
        assert_eq!((page.width, page.height), (100, 80));
        // The left edge is white paper; the square spans x 20–80, y 0–60.
        let pixels = image::load_from_memory_with_format(&page.png, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(pixels.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(&pixels.get_pixel(40, 30).0[..3], &[0, 0, 0]);
        assert!(Document::open(b"not a pdf".to_vec()).is_err());
    }
}
