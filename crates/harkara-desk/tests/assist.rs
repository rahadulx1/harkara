use harkara_desk::{
    assist::{
        json_colors, open_variable, script_words, used_variables, visible_rows, Color, SideRow,
    },
    backend::CollectionTree,
    draft::{bulk_text, parse_bulk, Row},
};
use harkara_store::{Kind, TreeRow};
use std::collections::HashSet;

#[test]
fn an_unfinished_variable_is_found_before_the_cursor() {
    assert_eq!(open_variable("http://{{ho", 11), Some(7));
    assert_eq!(open_variable("{{a}}/{{", 8), Some(6));
    assert_eq!(open_variable("{{a}}", 5), None);
    assert_eq!(open_variable("{{a}}", 3), Some(0));
    assert_eq!(open_variable("{a", 2), None);
    assert_eq!(open_variable("{{a b\n c", 8), None);
    assert_eq!(
        open_variable("é{{", 1),
        None,
        "a cursor inside a character is harmless"
    );
}

#[test]
fn used_variables_are_listed_once_in_order() {
    assert_eq!(
        used_variables("{{b}}/{{a}}?{{b}}&{{$guid}}{{}}{{x"),
        ["b", "a", "$guid"]
    );
}

#[test]
fn bulk_text_round_trips() {
    let mut off = Row::new("X-B", "a:b");
    off.enabled = false;
    let rows = [Row::new("A", "1"), off];
    assert_eq!(bulk_text(&rows), "A:1\n//X-B:a:b");
    assert_eq!(
        parse_bulk("A: 1\n\n// X-B:a:b\nflag"),
        [rows[0].clone(), rows[1].clone(), Row::new("flag", "")]
    );
}

#[test]
fn json_lines_are_colored() {
    let line = r#"  "a\"b": [1.5, true, "x"],"#;
    let parts: Vec<_> = json_colors(line)
        .into_iter()
        .map(|(r, c)| (&line[r], c))
        .collect();
    assert_eq!(
        parts,
        [
            (r#""a\"b""#, Color::Key),
            ("1.5", Color::Number),
            ("true", Color::Word),
            (r#""x""#, Color::Text)
        ]
    );
    assert!(json_colors("\"unfinished").len() == 1);
}

#[test]
fn only_open_folders_show_their_contents() {
    let row = |id: &str, depth, kind| TreeRow {
        id: id.into(),
        parent: None,
        depth,
        kind,
        name: id.into(),
        method: "GET".into(),
    };
    let rows = [
        row("f", 0, Kind::Folder),
        row("g", 1, Kind::Folder),
        row("x", 2, Kind::Request),
        row("y", 0, Kind::Request),
    ];
    let tree = [CollectionTree {
        id: "c".into(),
        name: "C".into(),
        rows: rows.to_vec().into(),
        folder: None,
    }];
    let shown = |closed: &[&str], open: &[&str]| -> Vec<String> {
        let set = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        visible_rows(&tree, &set(closed), &set(open))
            .into_iter()
            .map(|r| match r {
                SideRow::Collection(c) => tree[c].id.clone(),
                SideRow::Item(c, i) => tree[c].rows[i].id.clone(),
            })
            .collect()
    };
    assert_eq!(shown(&[], &[]), ["c", "f", "y"]);
    assert_eq!(shown(&[], &["f"]), ["c", "f", "g", "y"]);
    assert_eq!(shown(&[], &["f", "g"]), ["c", "f", "g", "x", "y"]);
    assert_eq!(shown(&[], &["g"]), ["c", "f", "y"]);
    assert_eq!(shown(&["c"], &["f"]), ["c"]);
}

#[test]
fn script_words_complete_the_current_path() {
    let (start, words) = script_words("x = pm.env", 10);
    assert_eq!(start, 4);
    assert!(words
        .iter()
        .any(|w| w.text.starts_with("pm.environment.set(")));
    assert!(words.iter().all(|w| w.text.starts_with("pm.env")));
    assert!(script_words("const a = 1", 11).1.is_empty());
    assert!(script_words("test", 4)
        .1
        .iter()
        .any(|w| w.text.starts_with("pm.test(\"Status code is 200\"")));
}
