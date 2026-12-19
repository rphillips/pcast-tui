//! Show notes as plain text. Feeds provide them as HTML, of any quality.

use std::borrow::Cow;

const BULLET: &str = "• ";

/// Paragraphs are separated by blank lines; lines aren't wrapped.
pub(super) fn to_text(html: &str) -> String {
    let is_html = html
        .split('<')
        .skip(1)
        .any(|rest| rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/'));
    let mut out = String::new();
    if !is_html {
        // Line breaks only mean something without tags.
        for line in html.lines() {
            push_text(&mut out, line);
            line_break(&mut out);
        }
        return out.trim().to_string();
    }

    let mut link: Option<(String, usize)> = None;
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        push_text(&mut out, &rest[..start]);
        rest = &rest[start..];
        if rest.starts_with("<!--") {
            rest = rest.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) {
            push_text(&mut out, "<");
            rest = &rest[1..];
            continue;
        }
        let end = tag_end(rest);
        let tag = &rest[1..end];
        rest = rest.get(end + 1..).unwrap_or("");

        let name_end = tag[1..]
            .find(|c: char| !c.is_ascii_alphanumeric())
            .map_or(tag.len(), |i| i + 1);
        match tag[..name_end].to_ascii_lowercase().as_str() {
            "br" => line_break(&mut out),
            "p" | "/p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "/h1" | "/h2" | "/h3"
            | "/h4" | "/h5" | "/h6" | "blockquote" | "/blockquote" | "/ul" | "/ol" => {
                separate(&mut out, 2)
            }
            "div" | "/div" | "ul" | "ol" | "/li" | "tr" | "/tr" | "hr" => separate(&mut out, 1),
            "li" => {
                // No blank line between items, whatever they contain.
                let text = out.trim_end().len();
                if out[..text]
                    .lines()
                    .last()
                    .is_some_and(|l| l.starts_with(BULLET))
                {
                    out.truncate(text);
                }
                separate(&mut out, 1);
                out.push_str(BULLET);
            }
            "a" => link = href(tag).map(|url| (url, out.len())),
            "/a" => {
                if let Some((url, start)) = link.take() {
                    let text = out.get(start..).unwrap_or("").trim();
                    if !text.is_empty() && bare(text) != bare(&url) {
                        out.truncate(out.trim_end_matches(' ').len());
                        out.push_str(" (");
                        push_text(&mut out, &url);
                        out.push(')');
                    }
                }
            }
            name @ ("script" | "style") => {
                let close = format!("</{name}");
                let at = rest.to_ascii_lowercase().find(&close);
                rest = at.map_or("", |at| &rest[at..]);
            }
            _ => {}
        }
    }
    push_text(&mut out, rest);
    out.trim().to_string()
}

/// Where the tag that `html` starts with ends. A `>` in a quoted value
/// doesn't count, unless the quotes are unbalanced.
fn tag_end(html: &str) -> usize {
    let mut quote = None;
    for (i, c) in html.char_indices() {
        match (quote, c) {
            (None, '>') => return i,
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if q == c => quote = None,
            _ => {}
        }
    }
    html.find('>').unwrap_or(html.len())
}

/// The web address a link goes to.
fn href(tag: &str) -> Option<String> {
    let at = tag.to_ascii_lowercase().find("href=")?;
    let value = &tag[at + "href=".len()..];
    let url = match value.chars().next()? {
        quote @ ('"' | '\'') => value[1..].split(quote).next()?,
        _ => value.split_whitespace().next()?,
    };
    let url = html_escape::decode_html_entities(url.trim());
    let is_web = url.starts_with("http://") || url.starts_with("https://");
    is_web.then(|| url.into_owned())
}

/// An address without the parts that are often left out in text.
fn bare(url: &str) -> Cow<'_, str> {
    let url = url.trim_start_matches("https://");
    let url = url.trim_start_matches("http://");
    let url = url.trim_start_matches("www.");
    url.trim_end_matches(['/', '.']).to_lowercase().into()
}

/// Add text, with runs of whitespace as one space. Control characters, which
/// could affect the terminal, are dropped.
fn push_text(out: &mut String, html: &str) {
    for c in html_escape::decode_html_entities(html).chars() {
        if c.is_whitespace() {
            if !out.is_empty() && !out.ends_with([' ', '\n']) {
                out.push(' ');
            }
        } else if !c.is_control() {
            out.push(c);
        }
    }
}

/// Start a new line, leaving at most one line blank.
fn line_break(out: &mut String) {
    let breaks = out.len() - out.trim_end_matches('\n').len();
    separate(out, (breaks + 1).min(2));
}

/// Make sure at least `breaks` line breaks come before what's next.
fn separate(out: &mut String, breaks: usize) {
    if out.ends_with(BULLET) {
        return;
    }
    out.truncate(out.trim_end_matches(' ').len());
    if out.is_empty() {
        return;
    }
    while out.len() - out.trim_end_matches('\n').len() < breaks {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::to_text;

    #[test]
    fn paragraphs_lists_and_links() {
        let html = "<p></p><p>Tom &amp; Ann&#39;s  <b>show</b>\n&#43; more.<br /><br />Second&nbsp;part</p>\
                    <h2>Links</h2><ul><li><p>One</p></li>\n<li><A HREF='https://a.example/?x=1&amp;y=2'>Two </A>!</li></ul>\
                    <div>See <a href=\"http://www.example.com/\">example.com</a> or \
                    <a href=\"mailto:me@example.com\">write</a></div><div>End</div>";
        assert_eq!(
            to_text(html),
            "Tom & Ann's show + more.\n\nSecond part\n\nLinks\n\n• One\n\
             • Two (https://a.example/?x=1&y=2)!\n\nSee example.com or write\nEnd"
        );
    }

    #[test]
    fn plain_text_keeps_its_lines() {
        assert_eq!(
            to_text("One\ntwo < 3 &amp; 4\n\n\n\nfive"),
            "One\ntwo < 3 & 4\n\nfive"
        );
        assert_eq!(to_text(""), "");
    }

    #[test]
    fn broken_or_hostile_html() {
        assert_eq!(to_text("<p>a <3 b</p>"), "a <3 b");
        assert_eq!(
            to_text("a<!-- <p>no</p> -->b<style>p > a {}</style>c"),
            "abc"
        );
        assert!(!to_text("<p>x\u{1b}[31m&#27;&#x1b;&#155;</p>").contains(char::is_control));
        assert_eq!(
            to_text("<a title=\"a > b\" href=https://x.example>é</a>"),
            "é (https://x.example)"
        );
        assert_eq!(to_text("<p title=\"open>é</p>"), "é");
        for html in [
            "é<",
            "é<a",
            "<a href=",
            "<a href=\"é",
            "</",
            "<p",
            "<!--é",
            "<script>é",
            "<é>",
        ] {
            to_text(html);
        }
    }
}
