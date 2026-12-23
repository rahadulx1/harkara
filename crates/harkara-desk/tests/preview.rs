use harkara_desk::preview::Page;
use serde_json::json;

#[test]
fn pages_are_kept_away_from_everything_else() {
    let p = Page::html(b"<b>\xe9</b>", "text/html; charset=latin1");
    assert_eq!(
        (p.body.as_slice(), p.content_type.as_str()),
        (&b"<b>\xe9</b>"[..], "text/html; charset=latin1")
    );
    assert!(p.policy().starts_with("sandbox;") && p.policy().contains("script-src 'none'"));
    let p = Page::visualizer(
        &json!({"template": "</script><script>{{x}}", "data": {"x": "</script>"}}),
    );
    let body = String::from_utf8(p.body.clone()).unwrap();
    // Only the two scripts of the page itself end.
    assert_eq!(body.matches("</script").count(), 2);
    assert!(
        p.policy().starts_with("sandbox allow-scripts;")
            && !p.policy().contains("allow-same-origin")
    );
}
