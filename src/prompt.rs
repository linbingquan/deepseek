use std::io::{self, IsTerminal, Read};

/// Resolve the prompt from stdin (auto-detect terminal, use stdin as reader).
pub fn resolve_prompt_from_stdin(prompt: Option<String>) -> Result<String, String> {
    let mut reader = io::stdin();
    resolve_prompt(prompt, reader.is_terminal(), &mut reader)
}

/// Internal implementation: resolve prompt with injectable reader.
/// The caller provides reader and is_terminal for testing.
///
/// Whitespace-only input is rejected, but the prompt itself is never trimmed:
/// leading indentation matters for Markdown and code snippets.
pub fn resolve_prompt<R: Read>(
    prompt: Option<String>,
    is_terminal: bool,
    mut reader: R,
) -> Result<String, String> {
    if let Some(p) = prompt {
        if p.trim().is_empty() {
            return Err(
                "prompt is empty. Provide a positional argument or pipe text into stdin."
                    .to_string(),
            );
        }
        return Ok(p);
    }

    if is_terminal {
        return Err(
            "no prompt provided. Usage: deepseek [OPTIONS] <prompt>\n       Or pipe input via stdin: echo 'hello' | deepseek"
                .to_string(),
        );
    }

    let mut buffer = String::new();
    reader
        .read_to_string(&mut buffer)
        .map_err(|e| format!("failed to read stdin: {}", e))?;
    let prompt = buffer.trim_end_matches('\n').to_string();
    if prompt.trim().is_empty() {
        return Err(
            "stdin input is empty. Provide input via a positional argument or pipe text into stdin."
                .to_string(),
        );
    }

    Ok(prompt)
}
