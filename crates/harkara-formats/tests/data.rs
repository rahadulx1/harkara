use harkara_formats::parse_data;
use serde_json::json;

#[test]
fn json_and_csv_rows_are_read() {
    assert_eq!(parse_data(r#"[{"a": 1}]"#).unwrap(), [json!({"a": 1})]);
    let rows =
        parse_data("\u{feff}id,name,code\n1,\"Ann, \"\"A\"\"\",\"007\"\r\n2.5,x,\n").unwrap();
    assert_eq!(
        rows,
        [
            json!({"id": 1, "name": "Ann, \"A\"", "code": "007"}),
            json!({"id": 2.5, "name": "x", "code": ""})
        ]
    );
    assert!(parse_data("{}").is_err());
    assert!(parse_data("").unwrap().is_empty());
}
