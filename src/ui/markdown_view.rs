//! Markdown files in NSH's rich editor: the file read into a document of
//! the starter kit (with tables), its Markdown written back as it is
//! edited, and what saving from there would drop of the file. A file with
//! what the editor would drop shows rendered instead, read-only, in NSH's
//! text view.

use std::collections::BTreeMap;
use std::path::Path;

use markdown::mdast;
use nsh_base::rich_editor::extensions::{ExtensionManager, kit, markdown::markdown};
use nsh_base::rich_editor::formats::{DocFormat, MarkdownFormat};
use nsh_base::rich_editor::state::{EditorState, EditorStateConfig};
use nsh_base::rich_editor::view::{
    EditorSession, NodeViews, RichEditorChange, RichEditorClasses, rich_editor,
};
use nsh_base::text_view::{CustomNode, Document, MarkdownOptions, Parser};
use nsh_base::{TextViewClasses, TextViewLinks, text_view};
use nsh_core::prelude::*;
use serde_json::json;

use super::icons::Icon;
use super::kit::{Size, Tone, btn, c, icon, mono, tok};
use super::state::Ws;

/// A Markdown file's document in the rich editor.
#[derive(Clone)]
pub struct RichDoc {
    pub session: EditorSession,
    /// What the find bar has the document mark.
    pub marks: super::find_bar::RichMarks,
    /// The text the document was read from.
    source: SharedString,
    /// What that document writes as. Writing normalizes the Markdown, so
    /// until an edit changes this the text is still `source`.
    read_as: String,
}

impl RichDoc {
    /// `text` read as Markdown; `None` when it cannot be.
    pub fn read(text: &SharedString) -> Option<Self> {
        let manager = ExtensionManager::with_core(vec![
            // Typing stays as typed (no smart quotes), and nothing is added
            // after the last block on its own.
            kit::starter_kit().configure(json!({ "typography": false, "trailingNode": false })),
            kit::table_kit(),
        ])
        .ok()?;
        let schema = manager.schema().clone();
        let format = MarkdownFormat::default();
        let doc = format.parse(&schema, text).ok()?;
        let read_as = format.serialize(&doc).ok()?;
        // Markdown shortcuts, and pastes and copies as Markdown; the find
        // bar's marks.
        let marks = super::find_bar::RichMarks::default();
        let mut plugins = markdown(Default::default());
        plugins.extend(manager.plugins());
        plugins.push(marks.plugin());
        let state =
            EditorState::create(EditorStateConfig::new(schema).doc(doc).plugins(plugins)).ok()?;
        Some(Self {
            session: EditorSession::new(state, NodeViews::new()),
            marks,
            source: text.clone(),
            read_as,
        })
    }

    /// The document's Markdown, or `source` while it writes as it did when
    /// read.
    fn written(&self) -> Option<String> {
        MarkdownFormat::default()
            .serialize(self.session.state().doc())
            .ok()
            .filter(|markdown| *markdown != self.read_as)
    }

    /// The file's text as the document has it now.
    pub fn text(&self) -> SharedString {
        self.written()
            .map_or_else(|| self.source.clone(), SharedString::from)
    }

    /// Whether the document has formatting Markdown cannot write
    /// (underlines, highlights): edits its text does not show. A document
    /// read from Markdown has none.
    pub fn has_unwritable(&self) -> bool {
        !MarkdownFormat::default()
            .losses(self.session.state().doc())
            .is_empty()
    }

    /// What writing the document drops, in words: the formatting Markdown
    /// cannot write, and once its Markdown is written instead of the
    /// source, what the source had that the document does not keep.
    pub fn losses(&self) -> Vec<String> {
        let mut lost: Vec<String> = match self.written() {
            Some(_) => source_losses(&self.source)
                .into_iter()
                .map(String::from)
                .collect(),
            None => Vec::new(),
        };
        for name in MarkdownFormat::default().losses(self.session.state().doc()) {
            let word = match name.as_str() {
                "underline" => "underlines".to_string(),
                "highlight" => "highlights".to_string(),
                "subscript" => "subscripts".to_string(),
                "superscript" => "superscripts".to_string(),
                "textStyle" => "text styles".to_string(),
                _ => name,
            };
            if !lost.contains(&word) {
                lost.push(word);
            }
        }
        lost
    }
}

/// What `text` has that the editor reads as plain text or drops.
pub fn source_losses(text: &str) -> Vec<&'static str> {
    let mut options = markdown::ParseOptions::gfm();
    options.constructs.frontmatter = true;
    let Ok(root) = markdown::to_mdast(text, &options) else {
        return Vec::new();
    };
    let mut lost = Vec::new();
    collect_losses(&root, &mut lost);
    lost
}

fn collect_losses(node: &mdast::Node, lost: &mut Vec<&'static str>) {
    use mdast::Node;
    let what = match node {
        Node::Yaml(_) | Node::Toml(_) => Some("front matter"),
        // HTML tables are read as tables.
        Node::Html(html) if !is_html_table(&html.value) => Some("HTML"),
        Node::FootnoteDefinition(_) | Node::FootnoteReference(_) => Some("footnotes"),
        Node::Definition(_) | Node::LinkReference(_) | Node::ImageReference(_) => {
            Some("reference links")
        }
        Node::Code(code) if code.meta.is_some() => Some("code fence info"),
        _ => None,
    };
    if let Some(what) = what
        && !lost.contains(&what)
    {
        lost.push(what);
    }
    for child in node.children().into_iter().flatten() {
        collect_losses(child, lost);
    }
}

fn is_html_table(html: &str) -> bool {
    html.trim_start()
        .get(..6)
        .is_some_and(|start| start.eq_ignore_ascii_case("<table"))
}

/// The rich editor over `session`'s document, in a column of reading
/// width.
pub fn rich_view(ws: Ws, session: EditorSession) -> impl IntoElement {
    view().test_id("rich-editor").flex_1().child(
        rich_editor()
            .editor(session)
            .component_ref(&ws.rich_editor)
            .classes(classes())
            .accessibility_label(Some(SharedString::from("Markdown")))
            .on_change(move |_: &RichEditorChange| ws.rich_changed())
            .flex_1(),
    )
}

/// `text` rendered, read-only, for a file in `folder` the rich editor
/// would not keep whole; a note above says why and offers its text.
pub fn preview(ws: Ws, source: &str, folder: &Path) -> impl IntoElement {
    let losses = source_losses(source);
    let what = match losses.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let note = view()
        .flex_row()
        .flex_none()
        .items_center()
        .m_2()
        .mb_0()
        .pl_3()
        .pr_1()
        .py_1()
        .gap_2()
        .rounded(px(7.0))
        .bg(move || tok("blue").opacity(0.08))
        .border_1()
        .border_color(move || tok("blue").opacity(0.3))
        .child(icon(Icon::FileText, 15.0, c("blue")))
        .child(
            text(format!(
                "A preview: the rich editor can't keep this file's {what}. Edit it as text instead."
            ))
            .flex_1()
            .text_sm()
            .text_color(c("foreground")),
        )
        .child(btn(
            Tone::Ghost,
            Size::Tiny,
            Some(Icon::FileCode),
            Some("Edit as Text".into()),
            move || ws.toggle_raw(),
        ));
    let page = text_view()
        .document(Some(document(source, folder)))
        .selectable(true)
        .links(TextViewLinks::Open)
        .classes(preview_classes())
        .render_custom(|node: &CustomNode| front_matter(node))
        .w_full()
        .max_w(px(768.0))
        .self_center()
        .px_10()
        .pt_6()
        .pb_24();
    view()
        .test_id("markdown-preview")
        .flex_1()
        .min_h(px(0.0))
        .child(note)
        .child(scroll().flex_1().child(page))
}

/// The front matter, as its YAML in a quiet block: the only custom node
/// the preview reads.
fn front_matter(node: &CustomNode) -> AnyElement {
    view()
        .mb_4()
        .px_4()
        .py_3()
        .rounded_md()
        .bg(c("muted"))
        .child(
            text(node.text.trim_end().to_owned())
                .font_family(mono())
                .text_size(px(12.5))
                .line_height(px(20.0))
                .text_color(c("muted-foreground")),
        )
        .into_element()
}

/// `text` read as GitHub shows a README (front matter, HTML, formulas,
/// alerts), its images' relative paths made the files' in `folder`: NSH
/// loads a file only by its full path.
fn document(text: &str, folder: &Path) -> Document {
    let options = MarkdownOptions {
        frontmatter: true,
        ..MarkdownOptions::default()
    };
    let document = Parser::new().options(options).markdown(text);
    let Ok(mut value) = serde_json::to_value(&document) else {
        return document;
    };
    resolve_images(&mut value, folder);
    serde_json::from_value(value).unwrap_or(document)
}

/// Makes the `src` of every image in `value` (a document as JSON) a path
/// in `folder` when it is relative: not a URL, a `data:` URI or a path
/// from the root. An image on another machine's share is dropped.
fn resolve_images(value: &mut serde_json::Value, folder: &Path) {
    match value {
        serde_json::Value::Object(map) => {
            if map.get("type").and_then(|t| t.as_str()) == Some("image")
                && let Some(serde_json::Value::String(src)) = map.get_mut("src")
            {
                // Checked as written: joined to the folder, `\\host\share`
                // is a file name on macOS and Linux and no longer looks like
                // a share.
                if !on_a_share(src)
                    && !src.is_empty()
                    && !src.contains(':')
                    && !src.starts_with('/')
                    && !src.starts_with('#')
                {
                    *src = folder.join(&*src).display().to_string();
                }
                if on_a_share(src) {
                    src.clear();
                }
            }
            for child in map.values_mut() {
                resolve_images(child, folder);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                resolve_images(item, folder);
            }
        }
        _ => {}
    }
}

/// Whether an image's `src` names a file on another machine: a UNC path
/// (`\host\share`, `//host/share`) or a `file:` URL with a host. Windows
/// signs in to such a share with the user's account, so a README opened in
/// the preview could hand their password's hash to whoever runs the host.
fn on_a_share(src: &str) -> bool {
    let src = percent_decoded(src.trim());
    let unc = |path: &str| {
        let mut start = path.chars().take(2);
        start.all(|c| c == '/' || c == '\\') && path.chars().count() > 2
    };
    if unc(&src) {
        return true;
    }
    let Some(rest) = src
        .get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file:"))
        .map(|_| &src[5..])
    else {
        return false;
    };
    let Some(after) = rest.strip_prefix("//").or_else(|| rest.strip_prefix(r"\\")) else {
        return unc(rest);
    };
    let end = after.find(['/', '\\']).unwrap_or(after.len());
    let (host, path) = after.split_at(end);
    !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) || unc(path)
}

/// `text` with its `%XX` escapes read as the bytes they stand for.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[at], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                at += 3;
            }
            (byte, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The preview's look, the rich editor's.
fn preview_classes() -> TextViewClasses {
    TextViewClasses {
        root: Some("text-[15px] leading-relaxed gap-3".into()),
        heading1: Some("text-[28px] leading-tight pb-2 border-b border-border".into()),
        heading2: Some("text-[22px] leading-snug pb-1.5 border-b border-border".into()),
        code: Some("font-mono text-[13px] bg-muted".into()),
        code_block: Some("rounded-md bg-muted".into()),
        link: Some("text-primary underline".into()),
        ..TextViewClasses::default()
    }
}

/// The document's look, in the theme's colors: GitHub's reading of
/// Markdown, roughly.
fn classes() -> RichEditorClasses {
    let map = |pairs: &[(&str, &str)]| -> Option<BTreeMap<String, String>> {
        Some(
            pairs
                .iter()
                .map(|(name, class)| (name.to_string(), class.to_string()))
                .collect(),
        )
    };
    let mut classes = RichEditorClasses::default();
    classes.root = Some("text-[15px] leading-relaxed".into());
    classes.content = Some("w-full max-w-3xl self-center px-10 pt-6 pb-24".into());
    classes.bullet_marker = Some("text-muted-foreground".into());
    classes.ordered_marker = Some("text-muted-foreground".into());
    classes.task_checkbox = Some("mt-1 mr-2".into());
    classes.nodes = map(&[
        ("paragraph", "my-2"),
        ("heading", "font-semibold"),
        (
            "heading[level=1]",
            "text-[28px] leading-tight mt-6 mb-3 pb-2 border-b border-border",
        ),
        (
            "heading[level=2]",
            "text-[22px] leading-snug mt-6 mb-2 pb-1.5 border-b border-border",
        ),
        ("heading[level=3]", "text-lg mt-5 mb-2"),
        ("heading[level=4]", "text-base mt-4 mb-1.5"),
        ("heading[level=5]", "text-sm mt-4 mb-1.5"),
        (
            "heading[level=6]",
            "text-sm mt-4 mb-1.5 text-muted-foreground",
        ),
        (
            "blockquote",
            "my-3 pl-4 border-l-[3px] border-border text-muted-foreground",
        ),
        (
            "codeBlock",
            "my-3 px-4 py-3 rounded-md bg-muted font-mono text-[13px] leading-5",
        ),
        ("horizontalRule", "my-6 h-px bg-border"),
        ("bulletList", "my-2 pl-8"),
        ("orderedList", "my-2 pl-8"),
        ("taskList", "my-2 pl-1"),
        ("listItem", "my-0.5"),
        ("taskItem", "my-0.5"),
        ("image", "my-3 rounded-md"),
        ("table", "my-3"),
        ("tableCell", "px-3 py-1.5 border border-border"),
        (
            "tableHeader",
            "px-3 py-1.5 border border-border bg-muted font-semibold",
        ),
    ]);
    classes.marks = map(&[
        ("bold", "font-semibold"),
        ("italic", "italic"),
        ("strike", "line-through"),
        ("underline", "underline"),
        ("code", "font-mono text-[13px] bg-muted"),
        ("link", "text-primary underline"),
        ("highlight", "bg-yellow/30"),
    ]);
    classes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preview_finds_images_beside_the_file() {
        let source = "![a](img/a.png) ![b](https://example.com/b.png) ![c](/abs/c.png)\n\n\
                      <img src=\"d.png\">\n";
        let document = document(source, Path::new("/repo/docs"));
        let json = serde_json::to_string(&document).unwrap();
        assert!(json.contains(r#""src":"/repo/docs/img/a.png""#), "{json}");
        assert!(
            json.contains(r#""src":"https://example.com/b.png""#),
            "{json}"
        );
        assert!(json.contains(r#""src":"/abs/c.png""#), "{json}");
        assert!(json.contains(r#""src":"/repo/docs/d.png""#), "{json}");
        // Front matter is a block of its own, not a rule and a heading.
        let document = super::document("---\ntitle: x\n---\n\n# Hi\n", Path::new("/"));
        let json = serde_json::to_string(&document).unwrap();
        assert!(json.contains(r#""name":"frontmatter""#), "{json}");
        assert!(!json.contains(r#""type":"rule""#), "{json}");
    }

    #[test]
    fn images_on_other_machines_are_dropped() {
        for shared in [
            "file://attacker/share/x.png",
            "FILE://attacker/x.png",
            "file:////attacker/share/x.png",
            "file://localhost//attacker/x.png",
            "file://%61ttacker/x.png",
            "file:///%2F%2Fattacker/x.png",
            r"\\attacker\share\x.png",
            "//attacker/share/x.png",
            r"/\attacker\x.png",
        ] {
            assert!(on_a_share(shared), "{shared}");
            let source = format!("<img src=\"{shared}\">\n");
            let json = serde_json::to_string(&document(&source, Path::new("/repo"))).unwrap();
            assert!(!json.contains("attacker"), "{shared}: {json}");
        }
        for local in [
            "file:///C:/Users/a.png",
            "file://localhost/D:/x.png",
            "file:///home/me/a.png",
            r"C:\Users\a.png",
            "/abs/c.png",
            "img/a.png",
            "https://example.com/b.png",
            "data:image/png;base64,AAAA",
        ] {
            assert!(!on_a_share(local), "{local}");
        }
    }

    #[test]
    fn an_unedited_document_is_its_source() {
        // Setext headings and `*` bullets write differently.
        let source = SharedString::from("Title\n=====\n\n* one\n* two\n");
        let doc = RichDoc::read(&source).unwrap();
        assert_eq!(doc.text(), source);
        assert!(doc.losses().is_empty());
    }

    #[test]
    fn an_edit_writes_the_documents_markdown() {
        let doc = RichDoc::read(&"Title\n=====\n\n* one\n".into()).unwrap();
        let state = doc.session.state();
        let mut tr = state.tr();
        tr.insert_text("My ", Some(1), None);
        doc.session.dispatch(tr).unwrap();
        assert_eq!(doc.text(), "# My Title\n\n- one\n");
    }

    #[test]
    fn losses_name_what_the_file_had() {
        let source = "---\ntitle: x\n---\n\nText <b>bold</b>[^1] and [a][ref].\n\n\
                      [^1]: Note.\n\n[ref]: https://example.com\n\n```rust title=\"a\"\nx\n```\n\n\
                      <table><tr><td>cell</td></tr></table>\n";
        assert_eq!(
            source_losses(source),
            [
                "front matter",
                "HTML",
                "footnotes",
                "reference links",
                "code fence info"
            ]
        );
        assert!(source_losses("# Plain\n\n| a |\n| - |\n| b |\n").is_empty());

        // Nothing is lost before an edit. An underline alone leaves the
        // text as it was, so only the underline is lost; once the text is
        // written anew, the file's HTML is too.
        let doc = RichDoc::read(&"<br>\n\nword\n".into()).unwrap();
        assert!(doc.losses().is_empty());
        assert!(!doc.has_unwritable());
        let state = doc.session.state();
        let mut tr = state.tr();
        let end = state.doc().content().size();
        tr.add_mark(0, end, state.schema().mark("underline", None).unwrap())
            .unwrap();
        doc.session.dispatch(tr).unwrap();
        assert!(doc.has_unwritable());
        assert_eq!(doc.text(), "<br>\n\nword\n");
        assert_eq!(doc.losses(), ["underlines"]);
        let mut tr = doc.session.state().tr();
        tr.insert_text("a ", Some(end - 5), None);
        doc.session.dispatch(tr).unwrap();
        assert_eq!(doc.losses(), ["HTML", "underlines"]);
    }
}
