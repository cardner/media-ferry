//! Reads the subscription list other podcast apps export (OPML).

use std::collections::HashSet;

use quick_xml::events::Event;

use super::{http, xml};

/// A podcast named in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outline {
    pub title: String,
    pub url: String,
}

/// Every feed in the file, once each, whatever folders they are in.
pub fn parse(bytes: &[u8]) -> Result<Vec<Outline>, String> {
    let text = xml::to_text(bytes);
    let mut reader = xml::reader(&text);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut is_opml = false;
    loop {
        let tag = match reader.read_event() {
            Ok(Event::Start(t) | Event::Empty(t)) => t,
            Ok(Event::Eof) => break,
            Ok(_) => continue,
            Err(_) if is_opml => return Err("the OPML file is damaged part way through".into()),
            Err(_) => return Err("that is not an OPML file".into()),
        };
        let name = xml::name(&tag);
        if name == "opml" {
            is_opml = true;
        }
        if name != "outline" {
            continue;
        }
        let attrs = xml::attributes(&tag);
        let title = [attrs.get("title"), attrs.get("text")]
            .into_iter()
            .find(|t| !t.trim().is_empty())
            .unwrap_or("");
        let Ok(url) = http::clean_url(attrs.get("xmlurl")) else {
            continue;
        };
        if seen.insert(http::same_key(&url)) {
            out.push(Outline {
                title: super::plain_text(title),
                url,
            });
        }
    }
    if !is_opml {
        return Err("that is not an OPML file".into());
    }
    if out.is_empty() {
        return Err("there are no podcasts in that file".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_lists_once_each() {
        let xml = "\u{feff}<?xml version='1.0'?><opml version='1.0'><body>\
            <outline text='Folder'><outline type='rss' text='A &amp; B' xmlUrl='https://a.example/f?x=1&amp;y=2'/>\
            <outline title='C' text='c' XMLURL='https://c.example/f?x=1&y=2'></outline></outline>\
            <outline text='again' xmlUrl='http://a.example/f?x=1&amp;y=2'/>\
            <outline text='bad' xmlUrl='file:///etc/passwd'/></body></opml>";
        let got = parse(xml.as_bytes()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].title, "A & B");
        assert_eq!(got[0].url, "https://a.example/f?x=1&y=2");
        assert_eq!(
            (got[1].title.as_str(), got[1].url.as_str()),
            ("C", "https://c.example/f?x=1&y=2")
        );
    }

    #[test]
    fn says_when_it_is_not_a_list() {
        assert!(parse(b"hello").unwrap_err().contains("not an OPML"));
        assert!(parse(b"<rss></rss>").unwrap_err().contains("not an OPML"));
        assert!(parse(b"<opml><body/></opml>")
            .unwrap_err()
            .contains("no podcasts"));
    }
}
