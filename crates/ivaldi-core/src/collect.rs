use anyhow::{Context, Result};
use regex::Regex;
use std::path::{Path, PathBuf};

/// Walk `project` and return the relative paths (with `/` separators) matching `include` and not
/// outweighed by `exclude`.
///
/// A path is excluded when its most specific matching exclude rule is more specific than its most
/// specific include rule. Errors on invalid glob patterns or unreadable directories.
pub fn collect_relative_paths(
    project: &Path,
    include: &[String],
    exclude: &[String],
) -> Result<Vec<String>> {
    let include_patterns: Vec<(String, Regex)> = include
        .iter()
        .map(|rule| Ok((rule.clone(), glob_to_regex(rule)?)))
        .collect::<Result<Vec<_>>>()?;
    let exclude_patterns: Vec<(String, Regex)> = exclude
        .iter()
        .map(|rule| Ok((rule.clone(), glob_to_regex(rule)?)))
        .collect::<Result<Vec<_>>>()?;

    let mut entries = Vec::new();
    walk(project, project, &mut entries)?;
    entries.sort();

    let mut collected = Vec::new();
    for relative in entries {
        let relative_string = relative.to_string_lossy().replace('\\', "/");
        let matching_includes: Vec<&str> = include_patterns
            .iter()
            .filter(|(_, regex)| regex.is_match(&relative_string))
            .map(|(rule, _)| rule.as_str())
            .collect();
        if matching_includes.is_empty() {
            continue;
        }
        let most_specific_include = matching_includes
            .iter()
            .map(|rule| specificity(rule))
            .max()
            .unwrap_or_default();

        let mut matching_exclusions: Vec<&str> = Vec::new();
        let mut candidates: Vec<PathBuf> = vec![relative.clone()];
        let mut parent = relative.parent();
        while let Some(value) = parent {
            if value.as_os_str().is_empty() {
                break;
            }
            candidates.push(value.to_path_buf());
            parent = value.parent();
        }
        for candidate in candidates {
            let candidate_string = candidate.to_string_lossy().replace('\\', "/");
            for (rule, regex) in &exclude_patterns {
                if regex.is_match(&candidate_string)
                    && !matching_exclusions.contains(&rule.as_str())
                {
                    matching_exclusions.push(rule.as_str());
                }
            }
        }
        let most_specific_exclusion = matching_exclusions
            .iter()
            .map(|rule| specificity(rule))
            .max();
        if most_specific_exclusion.is_some_and(|exclusion| exclusion > most_specific_include) {
            continue;
        }
        collected.push(relative_string);
    }
    Ok(collected)
}

/// Recursively collect paths under `directory` relative to `root`, including directories.
fn walk(root: &Path, directory: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("could not read {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_path_buf();
        output.push(relative);
        if entry.file_type()?.is_dir() {
            walk(root, &path, output)?;
        }
    }
    Ok(())
}

/// Rank a glob rule by specificity: more literal characters rank higher, more wildcards lower,
/// with the raw length as a tie-breaker.
fn specificity(rule: &str) -> (usize, isize, usize) {
    let literal = rule
        .chars()
        .filter(|character| !"*?[]".contains(*character))
        .count();
    let wildcard = rule
        .chars()
        .filter(|character| "*?[]".contains(*character))
        .count();
    (literal, -(wildcard as isize), rule.len())
}

/// Compile a glob pattern to an anchored regex.
///
/// Supports `*` (single path segment), `**` (recursive), `?`, and `[...]` character classes; other
/// characters are escaped. Errors when the resulting regex is invalid.
pub fn glob_to_regex(pattern: &str) -> Result<Regex> {
    let pattern = pattern.trim_end_matches('/');
    let chars: Vec<char> = pattern.chars().collect();
    let mut regex = String::from("^");
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '*' {
            if index + 1 < chars.len() && chars[index + 1] == '*' {
                // Consume all consecutive stars.
                while index + 1 < chars.len() && chars[index + 1] == '*' {
                    index += 1;
                }
                if index + 1 < chars.len() && chars[index + 1] == '/' {
                    index += 1;
                    regex.push_str("(?:.*/)?");
                } else {
                    regex.push_str(".*");
                }
            } else {
                regex.push_str("[^/]*");
            }
        } else if character == '?' {
            regex.push_str("[^/]");
        } else if character == '[' {
            let start = index;
            index += 1;
            let mut class = String::from("[");
            if index < chars.len() && chars[index] == '!' {
                class.push('^');
                index += 1;
            }
            while index < chars.len() && chars[index] != ']' {
                if chars[index] == '\\' {
                    class.push('\\');
                }
                class.push(chars[index]);
                index += 1;
            }
            if index >= chars.len() {
                regex.push_str(&regex::escape(&chars[start..].iter().collect::<String>()));
                break;
            }
            class.push(']');
            regex.push_str(&class);
        } else {
            regex.push_str(&regex::escape(&character.to_string()));
        }
        index += 1;
    }
    regex.push('$');
    Regex::new(&regex).with_context(|| format!("invalid glob pattern: {pattern}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_recursive_and_inline_double_star_patterns() -> Result<(), Box<dyn std::error::Error>>
    {
        let recursive = glob_to_regex("someproject/**/*")?;
        assert!(recursive.is_match("someproject/module.py"));
        assert!(recursive.is_match("someproject/storage/temp/__init__.py"));
        let inline = glob_to_regex("someproject/storage/temp/**init**.py")?;
        assert!(inline.is_match("someproject/storage/temp/__init__.py"));
        assert!(!inline.is_match("someproject/storage/temp/cache.db"));
        Ok(())
    }

    #[test]
    fn ranks_specificity_like_python() -> Result<(), Box<dyn std::error::Error>> {
        let broad = specificity("someproject/storage/temp/*");
        let specific = specificity("someproject/storage/temp/**init**.py");
        assert!(specific > broad);
        Ok(())
    }
}

#[cfg(test)]
mod more_tests {
    use super::*;

    #[test]
    fn handles_character_classes_errors_and_collection() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-collect-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(root.join("pkg"))?;
        std::fs::write(root.join("pkg/a1.py"), "x")?;
        std::fs::write(root.join("pkg/b.py"), "x")?;
        std::fs::write(root.join("pkg/c.txt"), "x")?;
        let files = collect_relative_paths(&root, &["pkg/[ab]*.py".to_string()], &[])?;
        assert!(files.iter().any(|file| file == "pkg/a1.py"));
        assert!(files.iter().any(|file| file == "pkg/b.py"));
        assert!(!files.iter().any(|file| file == "pkg/c.txt"));
        assert!(collect_relative_paths(&root, &["[z-a]".to_string()], &[]).is_err());
        assert!(collect_relative_paths(&root, &["pkg/[!a]*.py".to_string()], &[]).is_ok());
        assert!(collect_relative_paths(&root, &["pkg/[\\]]*.py".to_string()], &[]).is_ok());
        assert!(collect_relative_paths(&root, &[], &["[z-a]".to_string()]).is_err());
        assert!(glob_to_regex("a?c")?.is_match("abc"));
        assert!(glob_to_regex("pkg/[abc")?.is_match("pkg/[abc"));
        let _ = collect_relative_paths(&root.join("missing"), &[], &[]);
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}
