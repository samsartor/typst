use std::fmt::Write;

use comemo::{Track, Tracked};
use ecow::{EcoString, eco_format};
use typst_library::diag::{At, SourceResult, StrResult, bail};
use typst_library::foundations::Repr;
use typst_library::model::LateLinkResolver;
use typst_syntax::Span;

use crate::{
    HtmlDocument, HtmlElement, HtmlFrame, HtmlNode, HtmlTag, attr, charsets, property,
    tag,
};

/// Settings for HTML export.
#[derive(Debug, Default, Clone, Eq, PartialEq, Hash)]
pub struct HtmlOptions {
    /// Whether to format the HTML in a human-readable way.
    pub pretty: bool,
}

/// Encodes an HTML document into a string.
pub fn html(document: &HtmlDocument, options: &HtmlOptions) -> SourceResult<String> {
    let link_resolver = LateLinkResolver::new(None, document.introspector().as_ref());
    let w = Writer::new(link_resolver.track(), options.pretty);
    html_impl(w, document.root())
}

/// Encodes an HTML root element into a string as part of a bundle.
///
/// See `export_html` in `typst-bundle` for more details on why this takes the
/// root element instead of the document.
pub fn html_in_bundle(
    root: &HtmlElement,
    options: &HtmlOptions,
    link_resolver: Tracked<LateLinkResolver>,
) -> SourceResult<String> {
    let w = Writer::new(link_resolver, options.pretty);
    html_impl(w, root)
}

/// The shared implementation of [`html`] and [`html_in_bundle`].
fn html_impl(mut w: Writer, root: &HtmlElement) -> SourceResult<String> {
    w.buf.push_str("<!DOCTYPE html>");
    write_indent(&mut w);
    write_element(&mut w, root)?;
    if w.pretty {
        w.buf.push('\n');
    }
    Ok(w.buf)
}

/// Encodes HTML.
struct Writer<'a> {
    /// The output buffer.
    buf: String,
    /// The current indentation level
    level: usize,
    /// Used to resolve links between the document and contained frames as well
    /// as cross-document links in bundle export.
    link_resolver: Tracked<'a, LateLinkResolver<'a>>,
    /// Whether pretty printing is enabled.
    pretty: bool,
}

impl<'a> Writer<'a> {
    /// Creates a new writer.
    fn new(link_resolver: Tracked<'a, LateLinkResolver<'a>>, pretty: bool) -> Self {
        Self {
            buf: String::new(),
            level: 0,
            link_resolver,
            pretty,
        }
    }
}

/// Writes a newline and indent, if pretty printing is enabled.
fn write_indent(w: &mut Writer) {
    if w.pretty {
        w.buf.push('\n');
        for _ in 0..w.level {
            w.buf.push_str("  ");
        }
    }
}

/// Encodes an HTML node into the writer.
fn write_node(w: &mut Writer, node: &HtmlNode, escape_text: bool) -> SourceResult<()> {
    match node {
        HtmlNode::Tag(_) => {}
        HtmlNode::Text(text, span) => write_text(w, text, *span, escape_text)?,
        HtmlNode::Element(element) => write_element(w, element)?,
        HtmlNode::Frame(frame) => write_frame(w, frame),
        HtmlNode::Raw(raw, _) => w.buf.push_str(raw),
    }
    Ok(())
}

/// Encodes plain text into the writer.
fn write_text(w: &mut Writer, text: &str, span: Span, escape: bool) -> SourceResult<()> {
    for c in text.chars() {
        if escape || !charsets::is_valid_in_normal_element_text(c) {
            write_escape(w, c).at(span)?;
        } else {
            w.buf.push(c);
        }
    }
    Ok(())
}

/// Encodes one element into the writer.
fn write_element(w: &mut Writer, element: &HtmlElement) -> SourceResult<()> {
    w.buf.push('<');
    w.buf.push_str(&element.tag.resolve());

    for (attr, value) in &element.attrs.0 {
        w.buf.push(' ');
        w.buf.push_str(&attr.resolve());

        // If the string is empty, we can use shorthand syntax.
        // `<elem attr="">..</div` is equivalent to `<elem attr>..</div>`
        if !value.is_empty() {
            w.buf.push('=');
            w.buf.push('"');
            for c in value.chars() {
                if charsets::is_valid_in_attribute_value(c) {
                    w.buf.push(c);
                } else {
                    write_escape(w, c).at(element.span)?;
                }
            }
            w.buf.push('"');
        }
    }

    if tag::is_foreign_self_closing(element.tag) {
        w.buf.push('/');
    }

    w.buf.push('>');

    if tag::is_void(element.tag) || tag::is_foreign_self_closing(element.tag) {
        if !element.children.is_empty() {
            bail!(element.span, "HTML void elements must not have children");
        }
        return Ok(());
    }

    // See HTML spec § 13.1.2.5.
    if matches!(element.tag, tag::pre | tag::textarea) && starts_with_newline(element) {
        w.buf.push('\n');
    }

    if tag::is_raw(element.tag) {
        write_raw(w, element)?;
    } else if tag::is_escapable_raw(element.tag) {
        write_escapable_raw(w, element)?;
    } else if !element.children.is_empty() {
        write_children(w, element)?;
    }

    w.buf.push_str("</");
    w.buf.push_str(&element.tag.resolve());
    w.buf.push('>');

    Ok(())
}

/// Encodes the children of an element.
fn write_children(w: &mut Writer, element: &HtmlElement) -> SourceResult<()> {
    let pretty = w.pretty;
    let pretty_inside = allows_pretty_inside(element.tag)
        && element.children.iter().any(|node| match node {
            HtmlNode::Element(child) => wants_pretty_around(child),
            HtmlNode::Frame(_) => true,
            _ => false,
        });

    w.pretty &= pretty_inside;
    let mut indent = w.pretty;

    w.level += 1;
    for c in &element.children {
        let pretty_around = match c {
            HtmlNode::Tag(_) => continue,
            HtmlNode::Element(child) => w.pretty && wants_pretty_around(child),
            HtmlNode::Text(..) | HtmlNode::Frame(_) | HtmlNode::Raw(..) => false,
        };

        if core::mem::take(&mut indent) || pretty_around {
            write_indent(w);
        }
        write_node(w, c, element.pre_span)?;
        indent = pretty_around;
    }
    w.level -= 1;

    write_indent(w);
    w.pretty = pretty;

    Ok(())
}

/// Whether the first character in the element is a newline.
fn starts_with_newline(element: &HtmlElement) -> bool {
    for child in &element.children {
        match child {
            HtmlNode::Tag(_) => {}
            HtmlNode::Text(text, _) | HtmlNode::Raw(text, _) => {
                if !text.is_empty() {
                    return text.starts_with(['\n', '\r']);
                }
            }
            _ => return false,
        }
    }
    false
}

/// Encodes the contents of a raw text element.
fn write_raw(w: &mut Writer, element: &HtmlElement) -> SourceResult<()> {
    let text = collect_raw_text(element)?;

    if let Some(closing) = find_closing_tag(&text, element.tag) {
        bail!(
            element.span,
            "HTML raw text element cannot contain its own closing tag";
            hint: "the sequence `{closing}` appears in the raw text";
        )
    }

    let mode = if w.pretty { RawMode::of(element, &text) } else { RawMode::Keep };
    match mode {
        RawMode::Keep => {
            w.buf.push_str(&text);
        }
        RawMode::Wrap => {
            w.buf.push('\n');
            w.buf.push_str(&text);
            write_indent(w);
        }
        RawMode::Indent => {
            w.level += 1;
            for line in text.lines() {
                write_indent(w);
                w.buf.push_str(line);
            }
            w.level -= 1;
            write_indent(w);
        }
    }

    Ok(())
}

/// Encodes the contents of an escapable raw text element.
fn write_escapable_raw(w: &mut Writer, element: &HtmlElement) -> SourceResult<()> {
    walk_raw_text(element, |piece, span| write_text(w, piece, span, false))
}

/// Collects the textual contents of a raw text element.
fn collect_raw_text(element: &HtmlElement) -> SourceResult<String> {
    let mut text = String::new();
    walk_raw_text(element, |piece, span| {
        if let Some(c) = piece.chars().find(|&c| !charsets::is_w3c_text_char(c)) {
            return Err(unencodable(c)).at(span);
        }
        text.push_str(piece);
        Ok(())
    })?;
    Ok(text)
}

/// Iterates over the textual contents of a raw text element.
fn walk_raw_text(
    element: &HtmlElement,
    mut f: impl FnMut(&str, Span) -> SourceResult<()>,
) -> SourceResult<()> {
    for c in &element.children {
        match c {
            HtmlNode::Tag(_) => continue,
            HtmlNode::Text(text, span) => f(text, *span)?,
            HtmlNode::Element(HtmlElement { span, .. })
            | HtmlNode::Frame(HtmlFrame { span, .. })
            | HtmlNode::Raw(_, span) => {
                bail!(*span, "HTML raw text element cannot have non-text children")
            }
        }
    }
    Ok(())
}

/// Finds a closing sequence for the given tag in the text, if it exists.
///
/// See HTML spec § 13.1.2.6.
fn find_closing_tag(text: &str, tag: HtmlTag) -> Option<&str> {
    let s = tag.resolve();
    let len = s.len();
    text.match_indices("</").find_map(|(i, _)| {
        let rest = &text[i + 2..];
        let disallowed = rest.len() >= len
            && rest[..len].eq_ignore_ascii_case(&s)
            && rest[len..].starts_with(['\t', '\n', '\u{c}', '\r', ' ', '>', '/']);
        disallowed.then(|| &text[i..i + 2 + len])
    })
}

/// How to format the contents of a raw text element.
enum RawMode {
    /// Just don't touch it.
    Keep,
    /// Newline after the opening and newline + indent before the closing tag.
    Wrap,
    /// Newlines after opening and before closing tag and each line indented.
    Indent,
}

impl RawMode {
    fn of(element: &HtmlElement, text: &str) -> Self {
        match element.tag {
            tag::script
                if !element.attrs.0.iter().any(|(attr, value)| {
                    *attr == attr::r#type && value != "text/javascript"
                }) =>
            {
                // Template literals can be multi-line, so indent may change
                // the semantics of the JavaScript.
                if text.contains('`') { Self::Wrap } else { Self::Indent }
            }
            tag::style => Self::Indent,
            _ => Self::Keep,
        }
    }
}

/// Whether we are allowed to add an extra newline at the start and end of the
/// element's contents.
///
/// Technically, users can change CSS `display` properties such that the
/// insertion of whitespace may actually impact the visual output. For example,
/// <https://www.w3.org/TR/css-text-3/#example-af2745cd> shows how adding CSS
/// rules to `<p>` can make it sensitive to whitespace. For this reason, we
/// should also respect the `style` tag in the future.
fn allows_pretty_inside(tag: HtmlTag) -> bool {
    if tag::mathml::is_mathml(tag) && !tag::mathml::is_token(tag) {
        return true;
    }
    let Some(display) = property::Display::default_for(tag) else { return false };
    (display == property::Display::Block && tag != tag::pre)
        || display.is_tabular()
        || display == property::Display::ListItem
        || tag == tag::head
}

/// Whether newlines should be added before and after the element if the parent
/// allows it.
///
/// In contrast to `allows_pretty_inside`, which is purely spec-driven, this is
/// more subjective and depends on preference.
fn wants_pretty_around(element: &HtmlElement) -> bool {
    match element.tag {
        tag::mathml::math => {
            element.attrs.get(attr::mathml::display).is_some_and(|v| v == "block")
        }
        t if tag::mathml::is_mathml(t) => true,
        tag::pre => true,
        t if tag::is_metadata_content(t) => true,
        t => allows_pretty_inside(t),
    }
}

/// Escape a character.
fn write_escape(w: &mut Writer, c: char) -> StrResult<()> {
    // See <https://html.spec.whatwg.org/multipage/syntax.html#syntax-charref>
    match c {
        '&' => w.buf.push_str("&amp;"),
        '<' => w.buf.push_str("&lt;"),
        '>' => w.buf.push_str("&gt;"),
        '"' => w.buf.push_str("&quot;"),
        '\'' => w.buf.push_str("&apos;"),
        c if charsets::is_w3c_text_char(c) && c != '\r' => {
            write!(w.buf, "&#x{:x};", c as u32).unwrap()
        }
        _ => return Err(unencodable(c)),
    }
    Ok(())
}

/// The error message for a character that cannot be encoded.
#[cold]
fn unencodable(c: char) -> EcoString {
    eco_format!("the character `{}` cannot be encoded in HTML", c.repr())
}

/// Encode a laid out frame into the writer.
fn write_frame(w: &mut Writer, frame: &HtmlFrame) {
    let svg = typst_svg::svg_in_html(
        &frame.inner,
        frame.text_size,
        w.pretty,
        frame.id.as_deref(),
        &eco_format!("{}", frame.css.to_inline()),
        &frame.anchors,
        w.link_resolver,
    );

    if w.pretty {
        // Indent the SVG after generation. This ensures the frame is cached no
        // matter the current indentation of the outer HTML.
        for (i, line) in svg.lines().enumerate() {
            if i != 0 {
                write_indent(w);
            }
            w.buf.push_str(line);
        }
    } else {
        w.buf.push_str(&svg);
    }
}

#[cfg(test)]
mod tests {
    use ecow::eco_vec;
    use typst_library::introspection::EmptyIntrospector;
    use typst_library::model::LateLinkResolver;
    use typst_syntax::Span;

    use super::*;

    fn encode_root(root: &HtmlElement, pretty: bool) -> SourceResult<String> {
        let empty = EmptyIntrospector;
        let resolver = LateLinkResolver::new(None, &empty);
        let w = Writer::new(resolver.track(), pretty);
        html_impl(w, root)
    }

    #[test]
    fn raw_node_emitted_verbatim_compact_and_pretty() {
        let body = HtmlElement::new(tag::body).with_children(eco_vec![
            HtmlElement::new(tag::p)
                .with_children(eco_vec![
                    HtmlNode::text("a ", Span::detached()),
                    HtmlNode::raw("<b>b</b>", Span::detached()),
                    HtmlNode::text(" c", Span::detached()),
                ])
                .into(),
            HtmlNode::raw("<!-- note --><script>console.log(1)</script>", Span::detached()),
        ]);
        let root = HtmlElement::new(tag::html).with_children(eco_vec![body.into()]);

        let compact = encode_root(&root, false).unwrap();
        assert_eq!(
            compact,
            "<!DOCTYPE html><html><body><p>a <b>b</b> c</p><!-- note --><script>console.log(1)</script></body></html>",
        );

        let pretty = encode_root(&root, true).unwrap();
        assert_eq!(
            pretty,
            "<!DOCTYPE html>\n<html>\n  <body>\n    <p>a <b>b</b> c</p>\n    <!-- note --><script>console.log(1)</script>\n  </body>\n</html>\n",
        );
    }

    #[test]
    fn raw_node_rejected_inside_raw_text_elements() {
        for raw_tag in [tag::script, tag::style, tag::textarea, tag::title] {
            let elem = HtmlElement::new(raw_tag)
                .with_children(eco_vec![HtmlNode::raw("x", Span::detached())]);
            let err = encode_root(&elem, false).unwrap_err();
            assert!(
                err[0].message.contains("cannot have non-text children"),
                "unexpected error for {raw_tag}: {:?}",
                err[0].message,
            );
        }
    }

    #[test]
    fn raw_node_starts_with_newline_in_pre() {
        for (children, expected) in [
            (
                eco_vec![HtmlNode::raw("\nline", Span::detached())],
                "<!DOCTYPE html><pre>\n\nline</pre>",
            ),
            (
                eco_vec![HtmlNode::raw("\r\nline", Span::detached())],
                "<!DOCTYPE html><pre>\n\r\nline</pre>",
            ),
            (
                eco_vec![
                    HtmlNode::raw("", Span::detached()),
                    HtmlNode::raw("\nline", Span::detached()),
                ],
                "<!DOCTYPE html><pre>\n\nline</pre>",
            ),
            (
                eco_vec![
                    HtmlNode::text("a", Span::detached()),
                    HtmlNode::raw("\nb", Span::detached()),
                ],
                "<!DOCTYPE html><pre>a\nb</pre>",
            ),
        ] {
            let pre = HtmlElement::new(tag::pre).with_children(children);
            assert_eq!(encode_root(&pre, false).unwrap(), expected);
        }
    }
}
