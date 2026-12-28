//! Friendly, user-facing progress output for long-running CLI commands.

use std::io::Write;

/// Writes numbered progress steps and short explanatory notes to a writer.
///
/// Output is intentionally plain and non-technical so users can follow along without
/// needing to understand the underlying tools.
pub struct Status<W: Write> {
    writer: W,
    total: usize,
    completed: usize,
}

impl<W: Write> Status<W> {
    /// Creates a reporter that expects `total` numbered steps.
    pub fn new(writer: W, total: usize) -> Self {
        Self {
            writer,
            total,
            completed: 0,
        }
    }

    /// Writes a heading line describing the operation.
    pub fn heading(&mut self, message: &str) {
        let _ = writeln!(self.writer, "{message}");
    }

    /// Writes the next numbered step, with an optional friendly explanation beneath it.
    pub fn step(&mut self, title: &str, detail: Option<&str>) {
        self.completed += 1;
        let _ = writeln!(self.writer, "  [{}/{}] {title}", self.completed, self.total);
        if let Some(detail) = detail {
            self.detail(detail);
        }
    }

    /// Writes an indented progress note beneath the current step.
    pub fn detail(&mut self, message: &str) {
        let _ = writeln!(self.writer, "        {message}");
    }

    /// Writes an indented warning beneath the current step.
    pub fn warning(&mut self, message: &str) {
        let _ = writeln!(self.writer, "        Warning: {message}");
    }

    /// Writes a final completion message, separated from the steps by a blank line.
    pub fn success(&mut self, message: &str) {
        let _ = writeln!(self.writer, "\n{message}");
    }

    /// Writes an indented line after the completion message, such as an output path.
    pub fn line(&mut self, message: &str) {
        let _ = writeln!(self.writer, "  {message}");
    }
}

impl Status<std::io::Stderr> {
    /// Creates a reporter that writes to standard error so command output stays clean.
    pub fn stderr(total: usize) -> Self {
        Self::new(std::io::stderr(), total)
    }
}

/// Returns captured process output as trimmed text, preferring standard error.
pub fn output_detail(output: &std::process::Output) -> String {
    detail_from_bytes(&output.stdout, &output.stderr)
}

/// Chooses the most useful captured stream and trims surrounding whitespace.
fn detail_from_bytes(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr_text = String::from_utf8_lossy(stderr);
    let stdout_text = String::from_utf8_lossy(stdout);
    let text = if stderr_text.trim().is_empty() {
        &stdout_text
    } else {
        &stderr_text
    };
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_numbered_steps_details_and_success() -> Result<(), Box<dyn std::error::Error>> {
        let mut buffer = Vec::new();
        let mut status = Status::new(&mut buffer, 2);
        status.heading("Building demo");
        status.step("First step", Some("Doing the first thing."));
        status.detail("Still working...");
        status.warning("Skipping a broken target.");
        status.step("Second step", None);
        status.success("Build complete!");
        status.line("dist/demo");
        let text = String::from_utf8(buffer)?;
        assert_eq!(
            text,
            "Building demo\n  [1/2] First step\n        Doing the first thing.\n        Still working...\n        Warning: Skipping a broken target.\n  [2/2] Second step\n\nBuild complete!\n  dist/demo\n"
        );
        Ok(())
    }

    #[test]
    fn picks_stderr_when_present_and_falls_back_to_stdout() {
        assert_eq!(
            detail_from_bytes(b"standard out", b"  standard error  \n"),
            "standard error"
        );
        assert_eq!(
            detail_from_bytes(b"  standard out  \n", b"   \n"),
            "standard out"
        );
        assert_eq!(detail_from_bytes(b"", b""), "");
    }
}
