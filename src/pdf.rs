//! PDF pages rendered to pixels, on a thread of their own so a slow page
//! never holds up the window.

use std::sync::Arc;
use std::sync::mpsc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// One rendered page, as BGRA pixels (what GPUI images hold).
pub struct Page {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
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
                    let bgra = pixmap
                        .data()
                        .iter()
                        .flat_map(|pixel| [pixel.b, pixel.g, pixel.r, pixel.a])
                        .collect();
                    let page = Page {
                        index,
                        width,
                        height,
                        bgra,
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
    fn renders_pages_on_request() {
        let document = Document::open(tiny_pdf()).unwrap();
        assert_eq!(document.pages, [(50., 40.)]);
        document.request(0, 2.);
        let page = document.rendered.recv_blocking().unwrap();
        assert_eq!((page.width, page.height), (100, 80));
        // The left edge is white paper; the square spans x 20–80, y 0–60.
        assert_eq!(&page.bgra[..4], &[255, 255, 255, 255]);
        let row = 30 * 100 * 4 + 40 * 4;
        assert_eq!(&page.bgra[row..row + 3], &[0, 0, 0]);
        assert!(Document::open(b"not a pdf".to_vec()).is_err());
    }
}
