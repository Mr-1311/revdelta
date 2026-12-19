//! Files shown as pictures rather than text, and where their bytes come
//! from. No UI types.

use std::path::Path;

use crate::git;

/// A picture format RevDelta shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
    Svg,
    Bmp,
    Tiff,
    Ico,
    Pnm,
}

impl ImageFormat {
    /// The MIME type of a `data:` URI holding the picture.
    pub fn mime(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Svg => "image/svg+xml",
            ImageFormat::Bmp => "image/bmp",
            ImageFormat::Tiff => "image/tiff",
            ImageFormat::Ico => "image/x-icon",
            ImageFormat::Pnm => "image/x-portable-anymap",
        }
    }
}

/// The image format of a file, by its name.
pub fn image_format(path: &Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" | "apng" => ImageFormat::Png,
        "jpg" | "jpeg" | "jfif" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        "pbm" | "pgm" | "ppm" | "pnm" => ImageFormat::Pnm,
        _ => return None,
    })
}

/// How a file is shown when it is not text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image(ImageFormat),
    Pdf,
    Audio,
    Video,
}

pub fn media_kind(path: &Path) -> Option<MediaKind> {
    if let Some(format) = image_format(path) {
        return Some(MediaKind::Image(format));
    }
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "pdf" => MediaKind::Pdf,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "oga" => MediaKind::Audio,
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "ogv" => MediaKind::Video,
        _ => return None,
    })
}

/// Width and height in pixels, read from the header (or an SVG's own size).
pub fn image_size(format: ImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    if format == ImageFormat::Svg {
        let tree = usvg::Tree::from_data(bytes, &usvg::Options::default()).ok()?;
        let size = tree.size();
        return Some((size.width().round() as u32, size.height().round() as u32));
    }
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// One version of a file: in a commit, the index or the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Version<'a> {
    /// `git show <rev>:<path>`, e.g. `HEAD` or a commit hash.
    Commit(&'a str),
    Index,
    WorkTree,
}

/// The file's bytes in `version`, or `None` where it does not exist there.
pub fn read_version(
    repo: impl git::AsTarget,
    path: &str,
    version: Version<'_>,
) -> Result<Option<Vec<u8>>, String> {
    let target = repo.as_target();
    let spec = match version {
        Version::WorkTree => match target {
            git::TargetRef::Local(local) => {
                let full = local.join(path);
                if !full.is_file() {
                    return Ok(None);
                }
                return std::fs::read(&full)
                    .map(Some)
                    .map_err(|err| format!("Could not read {path}: {err}"));
            }
            git::TargetRef::Remote {
                machine,
                path: root,
            } => {
                let full = machine.join_path(root, path);
                return crate::machine::remote::read_file_if_exists(
                    machine,
                    &full,
                    32 * 1024 * 1024,
                )
                .map_err(|err| err.message);
            }
        },
        Version::Index => format!(":{path}"),
        Version::Commit(rev) => format!("{rev}:{path}"),
    };
    // Absent in that version (added, deleted, untracked) is not an error.
    if git::run(target, &["cat-file", "-e", &spec]).is_err() {
        return Ok(None);
    }
    git::run_bytes(target, &["cat-file", "blob", &spec])
        .map(Some)
        .map_err(|err| err.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testing::{commit_all, repo};

    /// A transparent 2×3 PNG.
    fn png() -> Vec<u8> {
        use image::ImageEncoder as _;
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&[0; 2 * 3 * 4], 2, 3, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    #[test]
    fn formats_by_name() {
        assert_eq!(
            image_format(Path::new("a/Logo.PNG")),
            Some(ImageFormat::Png)
        );
        assert_eq!(image_format(Path::new("icon.svg")), Some(ImageFormat::Svg));
        assert_eq!(image_format(Path::new("notes.txt")), None);
        assert_eq!(image_format(Path::new("Makefile")), None);
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(media_kind(Path::new("a.pdf")), Some(MediaKind::Pdf));
        assert_eq!(media_kind(Path::new("Song.MP3")), Some(MediaKind::Audio));
        assert_eq!(media_kind(Path::new("clip.webm")), Some(MediaKind::Video));
        assert_eq!(
            media_kind(Path::new("x.png")),
            Some(MediaKind::Image(ImageFormat::Png))
        );
        assert_eq!(media_kind(Path::new("main.rs")), None);
    }

    #[test]
    fn sizes_of_raster_and_svg() {
        assert_eq!(image_size(ImageFormat::Png, &png()), Some((2, 3)));
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"/>"#;
        assert_eq!(image_size(ImageFormat::Svg, svg), Some((40, 20)));
        assert_eq!(image_size(ImageFormat::Png, b"not a png"), None);
    }

    #[test]
    fn versions_from_commit_index_and_worktree() {
        let dir = repo();
        let root = dir.path();
        let first = png();
        std::fs::write(root.join("a.png"), &first).unwrap();
        commit_all(root, "init");
        std::fs::write(root.join("a.png"), b"changed").unwrap();

        let read = |version| read_version(root, "a.png", version).unwrap();
        assert_eq!(read(Version::Commit("HEAD")), Some(first.clone()));
        assert_eq!(read(Version::Index), Some(first));
        assert_eq!(read(Version::WorkTree), Some(b"changed".to_vec()));
        assert_eq!(
            read_version(root, "gone.png", Version::Index).unwrap(),
            None
        );
        assert_eq!(
            read_version(root, "gone.png", Version::WorkTree).unwrap(),
            None
        );
    }
}
