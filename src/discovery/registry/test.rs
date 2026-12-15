use super::*;
use serde_json::json;

#[test]
fn query_reads_the_whole_settings_value() {
    for kind in ["REG_SZ", "REG_EXPAND_SZ"] {
        let output = format!(
            "\r\nHKEY_CURRENT_USER\\SOFTWARE\\Policies\\ClaudeCode\r\n    Settings    {kind}    {{\r\n  \"availableModels\": [\"opus\"], \"lockedEffortLevel\": \"high\"\r\n}}\r\n\r\n"
        );
        let policy = parse(output.as_bytes()).unwrap();
        assert_eq!(policy["availableModels"], json!(["opus"]));
        assert_eq!(policy["lockedEffortLevel"], "high");
    }
}

#[test]
fn invalid_output_is_never_absence() {
    for output in [
        &b""[..],
        b"key\nSettings REG_SZ []",
        b"key\nSettings REG_SZ {",
        b"key\nSettings REG_BINARY {}",
        b"key\nOther REG_SZ {}",
        b"key\nSettings REG_SZ {\"model\":\"\xff\"}",
    ] {
        assert!(parse(output).is_err());
    }
}
