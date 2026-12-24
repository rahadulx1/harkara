use harkara_desk::document::{pretty_json, Document};

fn pretty(s: &str) -> String {
    String::from_utf8(pretty_json(s.as_bytes()).unwrap()).unwrap()
}

#[test]
fn json_is_indented_without_changing_values() {
    assert_eq!(pretty(r#"{"a":[1,2.50,{}],"b":{"c":"x{,}\"y"},"d":[]}"#), "{\n  \"a\": [\n    1,\n    2.50,\n    {}\n  ],\n  \"b\": {\n    \"c\": \"x{,}\\\"y\"\n  },\n  \"d\": []\n}");
    assert_eq!(
        pretty(" [ 12345678901234567890 , null ] "),
        "[\n  12345678901234567890,\n  null\n]"
    );
}

#[test]
fn text_that_is_not_json_is_left_alone() {
    for bad in ["", "hello", "<a>", "{\"a\":", "[1]]", "[1,}", "{]"] {
        assert!(pretty_json(bad.as_bytes()).is_none(), "{bad}");
    }
}

#[test]
fn lines_are_split_and_long_ones_wrapped() {
    let d = Document::new(b"a\r\nb\n\nc".to_vec());
    assert_eq!(
        (0..d.len()).map(|i| d.line(i)).collect::<Vec<_>>(),
        ["a", "b", "", "c"]
    );
    let long = "é".repeat(5000);
    let d = Document::new(long.clone().into_bytes());
    assert!(d.len() > 1);
    assert_eq!((0..d.len()).map(|i| d.line(i)).collect::<String>(), long);
    assert_eq!(Document::new(vec![]).len(), 1);
    assert_eq!(Document::new(vec![0xff, b'a']).line(0), "\u{fffd}a");
}

#[test]
fn search_returns_lines_and_ignores_case() {
    let d = Document::new(b"Foo\nbar foo foo\nx".to_vec());
    assert_eq!(d.search("foo"), [0, 1, 1]);
    assert!(d.search("").is_empty());
    assert!(d.search("nope").is_empty());
}

#[test]
fn the_widest_line_is_known() {
    let widest = |text: &str| Document::new(text.as_bytes().to_vec()).widest();
    assert_eq!(widest(""), 0);
    assert_eq!(widest("a\nlonger\nbb"), 1);
    assert_eq!(widest("123456\n\t\t1"), 1);
    assert_eq!(widest("1234567\n你好你"), 0);
}

/// The plan allows 300 ms for the first screen of a 50 MB response and 500 ms for a search.
#[test]
fn fifty_megabytes_are_fast() {
    let row = r#"{"id":1234567,"name":"Some Name","tags":["a","b"],"ok":true},"#;
    let mut text = String::from("[");
    text.push_str(&row.repeat(50_000_000 / row.len()));
    text.push_str("{}]");
    let slack = if cfg!(debug_assertions) { 30.0 } else { 1.0 };
    let time = |f: &mut dyn FnMut()| {
        let t = std::time::Instant::now();
        f();
        t.elapsed().as_secs_f32()
    };
    let (mut p, mut d, mut n) = (None, None, 0);
    let format = time(&mut || p = pretty_json(text.as_bytes()));
    let index = time(&mut || d = p.take().map(Document::new));
    let search = time(&mut || n = d.as_ref().unwrap().search("no such text").len());
    eprintln!(
        "format {format:.3} s, index {index:.3} s, search {search:.3} s, {} lines",
        d.as_ref().unwrap().len()
    );
    assert_eq!(n, 0);
    assert!(search < 0.5 * slack, "search took {search}");
    assert!(
        format + index < 1.0 * slack,
        "formatting took {format}, indexing {index}"
    );
}
