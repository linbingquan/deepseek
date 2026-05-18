use deepseek::resolve_prompt;

fn make_reader(data: &str) -> &[u8] {
    data.as_bytes()
}

// ---- Direct-argument tests ----

#[test]
fn test_resolve_prompt_direct_arg() {
    let result = resolve_prompt(Some("hello".to_string()), true, &mut make_reader(""));
    assert_eq!(result.unwrap(), "hello");
}

#[test]
fn test_resolve_prompt_whitespace_arg_rejected() {
    // Whitespace-only prompts are meaningless; README promises exit code 1
    // for an "empty" prompt, which includes whitespace-only input.
    let result = resolve_prompt(Some("   \t".to_string()), true, &mut make_reader(""));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("prompt is empty"));
}

#[test]
fn test_resolve_prompt_preserves_inner_whitespace() {
    let original = "  indented code block\n  second line  ";
    let result = resolve_prompt(Some(original.to_string()), true, &mut make_reader(""));
    assert_eq!(result.unwrap(), original);
}

#[test]
fn test_resolve_prompt_multiline_arg() {
    let result = resolve_prompt(Some("hello\nworld".to_string()), true, &mut make_reader(""));
    assert_eq!(result.unwrap(), "hello\nworld");
}

#[test]
fn test_resolve_prompt_markdown() {
    let result = resolve_prompt(
        Some("# heading [link](url) `code` ---".to_string()),
        true,
        &mut make_reader(""),
    );
    assert_eq!(result.unwrap(), "# heading [link](url) `code` ---");
}

#[test]
fn test_resolve_prompt_unicode() {
    let result = resolve_prompt(Some("你好 🚀 世界".to_string()), true, &mut make_reader(""));
    assert_eq!(result.unwrap(), "你好 🚀 世界");
}

// ---- Empty-argument error ----

#[test]
fn test_resolve_prompt_empty_arg() {
    let result = resolve_prompt(Some("".to_string()), true, &mut make_reader(""));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("prompt is empty"));
}

// ---- Terminal → stdin error ----

#[test]
fn test_resolve_prompt_terminal_no_prompt() {
    let result = resolve_prompt(None, true, &mut make_reader(""));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no prompt provided"));
}

// ---- Stdin piped input ----

#[test]
fn test_resolve_prompt_piped_stdin() {
    let input = b"piped input\n";
    let result = resolve_prompt(None, false, &input[..]);
    assert_eq!(result.unwrap(), "piped input");
}

#[test]
fn test_resolve_prompt_piped_trailing_newlines() {
    let input = b"hello\n\n\n";
    let result = resolve_prompt(None, false, &input[..]);
    assert_eq!(result.unwrap(), "hello");
}

#[test]
fn test_resolve_prompt_piped_empty() {
    let input = b"";
    let result = resolve_prompt(None, false, &input[..]);
    assert!(result.is_err());
}

#[test]
fn test_resolve_prompt_piped_only_newlines() {
    let input = b"\n\n";
    let result = resolve_prompt(None, false, &input[..]);
    assert!(result.is_err());
}

#[test]
fn test_resolve_prompt_piped_only_whitespace() {
    let input = b"   \t  \n";
    let result = resolve_prompt(None, false, &input[..]);
    assert!(result.is_err());
}

#[test]
fn test_resolve_prompt_piped_multiline() {
    let input = b"line1\nline2\nline3\n";
    let result = resolve_prompt(None, false, &input[..]);
    assert_eq!(result.unwrap(), "line1\nline2\nline3");
}

#[test]
fn test_resolve_prompt_terminal_ignores_stdin() {
    let input = b"should not be read";
    let result = resolve_prompt(None, true, &input[..]);
    assert!(result.is_err());
}
