//! Markdown files in NSH's rich editor: the file read into a document of
//! the starter kit (with tables), its Markdown written back as it is
//! edited, and what saving from there would drop of the file.

use std::collections::BTreeMap;

use markdown::mdast;
use nsh_base::rich_editor::extensions::{ExtensionManager, kit, markdown::markdown};
use nsh_base::rich_editor::formats::{DocFormat, MarkdownFormat};
use nsh_base::rich_editor::state::{EditorState, EditorStateConfig};
use nsh_base::rich_editor::view::{
    EditorSession, NodeViews, RichEditorChange, RichEditorClasses, rich_editor,
};
use nsh_core::prelude::*;
use serde_json::json;

use super::state::Ws;

/// A Markdown file's document in the rich editor.
#[derive(Clone)]
pub struct RichDoc {
    pub session: EditorSession,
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
        // Markdown shortcuts, and pastes and copies as Markdown.
        let mut plugins = markdown(Default::default());
        plugins.extend(manager.plugins());
        let state =
            EditorState::create(EditorStateConfig::new(schema).doc(doc).plugins(plugins)).ok()?;
        Some(Self {
            session: EditorSession::new(state, NodeViews::new()),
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
fn source_losses(text: &str) -> Vec<&'static str> {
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
    classes.list_marker = Some("text-muted-foreground".into());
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
