#[test]
fn a_crash_is_noted_without_what_the_user_typed() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("crashes");
    harkara_desk::crash::install(folder.clone());
    for _ in 0..7 {
        let _ = std::thread::spawn(|| panic!("token s3cret")).join();
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let notes: Vec<_> = std::fs::read_dir(&folder).unwrap().collect();
    assert_eq!(notes.len(), 5);
    let text = std::fs::read_to_string(notes[0].as_ref().unwrap().path()).unwrap();
    assert!(
        text.replace('\\', "/").contains("tests/crash.rs:"),
        "{text}"
    );
    assert!(!text.contains("s3cret"));
    if let Ok(home) = std::env::var("HOME") {
        assert!(!text.contains(&home));
    }
}
