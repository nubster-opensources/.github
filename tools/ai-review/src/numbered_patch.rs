//! Renders a unified-diff patch with the new-file line number of each line.

use std::fmt::Write as _;

use crate::diff_context::parse_hunk_header;

/// Renders a unified-diff `patch` with the new-file line number of every
/// added and context line in a left gutter. The diff marker stays in column
/// one, so hunk parsing and added-line extraction read the numbered text
/// exactly as they read the raw patch.
#[must_use]
pub(crate) fn number_patch(patch: &str) -> String {
    let mut numbered = String::with_capacity(patch.len().saturating_add(patch.len() / 4));
    let mut new_line: Option<u32> = None;

    for (index, line) in patch.lines().enumerate() {
        if index > 0 {
            numbered.push('\n');
        }
        if let Some((start, _)) = parse_hunk_header(line) {
            new_line = Some(start);
            numbered.push_str(line);
            continue;
        }
        let Some(current) = new_line else {
            numbered.push_str(line);
            continue;
        };
        if let Some(text) = line.strip_prefix('-') {
            numbered.push_str("-      | ");
            numbered.push_str(text);
        } else if line.starts_with('\\') {
            numbered.push_str(line);
        } else {
            let (marker, text) = match line.strip_prefix('+') {
                Some(text) => ('+', text),
                None => (' ', line.strip_prefix(' ').unwrap_or(line)),
            };
            numbered.push(marker);
            let _ = write!(numbered, "{current:>5} | ");
            numbered.push_str(text);
            new_line = current.checked_add(1);
        }
    }
    if patch.ends_with('\n') {
        numbered.push('\n');
    }
    numbered
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::diff_context::parse_added_lines;

    const ONE_HUNK: &str = "@@ -1,4 +1,5 @@ fn main()\n fn main() {\n-    let x = 1;\n+    let x = 2;\n+    println!(\"{x}\");\n }";
    const MULTI_HUNK: &str = "@@ -1,4 +1,5 @@\n fn main() {\n-    let x = 1;\n+    let x = 2;\n+    println!(\"{x}\");\n }\n@@ -10,3 +11,4 @@ fn helper()\n fn helper() {\n+    do_thing();\n }\n@@ -40,2 +42,2 @@\n-    old();\n+    new();\n     tail();";
    const NEW_FILE: &str = "@@ -0,0 +1,3 @@\n+alpha\n+beta\n+gamma";
    const NO_NEWLINE: &str =
        "@@ -0,0 +1,2 @@\n+first\n+second\n\\ No newline at end of file\n@@ -10,1 +12,2 @@\n context\n+third";
    const NO_COUNT: &str = "@@ -5 +5 @@\n-before\n+after";
    const PREAMBLE: &str = "diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -3,2 +3,3 @@\n keep\n+added\n keep2";

    fn all_patches() -> Vec<&'static str> {
        vec![
            ONE_HUNK, MULTI_HUNK, NEW_FILE, NO_NEWLINE, NO_COUNT, PREAMBLE,
        ]
    }

    /// Reads the gutter numbers printed on `+` lines, ignoring any text that
    /// precedes the first hunk header.
    fn printed_added_numbers(numbered: &str) -> BTreeSet<u32> {
        let mut in_hunk = false;
        let mut numbers = BTreeSet::new();
        for line in numbered.lines() {
            if line.starts_with("@@") {
                in_hunk = true;
                continue;
            }
            if in_hunk && line.starts_with('+') {
                let gutter = line.get(1..6).expect("gutter of five columns");
                numbers.insert(gutter.trim().parse().expect("a number in the gutter"));
            }
        }
        numbers
    }

    #[test]
    fn printed_numbers_on_added_lines_equal_the_parsed_added_lines() {
        for patch in all_patches() {
            assert_eq!(
                printed_added_numbers(&number_patch(patch)),
                parse_added_lines(patch),
                "{patch}"
            );
        }
    }

    #[test]
    fn parsing_the_numbered_patch_yields_the_same_added_lines() {
        for patch in all_patches() {
            assert_eq!(
                parse_added_lines(&number_patch(patch)),
                parse_added_lines(patch),
                "{patch}"
            );
        }
    }

    #[test]
    fn a_one_hunk_patch_renders_exactly() {
        let expected = "@@ -1,4 +1,5 @@ fn main()\n     1 | fn main() {\n-      |     let x = 1;\n+    2 |     let x = 2;\n+    3 |     println!(\"{x}\");\n     4 | }";
        assert_eq!(number_patch(ONE_HUNK), expected);
    }

    #[test]
    fn a_new_file_starts_numbering_at_one() {
        let expected = "@@ -0,0 +1,3 @@\n+    1 | alpha\n+    2 | beta\n+    3 | gamma";
        assert_eq!(number_patch(NEW_FILE), expected);
    }

    #[test]
    fn a_header_without_a_count_starts_at_its_line() {
        let expected = "@@ -5 +5 @@\n-      | before\n+    5 | after";
        assert_eq!(number_patch(NO_COUNT), expected);
    }

    #[test]
    fn a_removed_line_has_an_empty_gutter() {
        let numbered = number_patch(ONE_HUNK);
        let removed = numbered
            .lines()
            .find(|line| line.starts_with('-'))
            .expect("a removed line");
        assert_eq!(removed, "-      |     let x = 1;");
    }

    #[test]
    fn a_context_line_carries_its_new_file_number() {
        let numbered = number_patch(MULTI_HUNK);
        let helper = numbered
            .lines()
            .find(|line| line.ends_with("| fn helper() {"))
            .expect("the context line of the second hunk");
        assert_eq!(helper, "    11 | fn helper() {");
    }

    #[test]
    fn the_counter_restarts_at_each_hunk_header() {
        let numbered = number_patch(MULTI_HUNK);
        assert!(numbered.contains("\n+   12 |     do_thing();"));
        assert!(numbered.contains("\n+   42 |     new();"));
        assert!(numbered.contains("\n    43 |     tail();"));
    }

    #[test]
    fn a_no_newline_marker_passes_through_and_does_not_advance_the_counter() {
        let numbered = number_patch(NO_NEWLINE);
        assert!(numbered.contains("\n\\ No newline at end of file\n"));
        assert!(numbered.contains("\n+   13 | third"));
    }

    #[test]
    fn an_addition_after_a_no_newline_marker_keeps_exact_numbers() {
        let patch = "@@ -3,2 +3,3 @@\n keep\n-last\n\\ No newline at end of file\n+last\n+more\n";
        let expected = "@@ -3,2 +3,3 @@\n     3 | keep\n-      | last\n\\ No newline at end of file\n+    4 | last\n+    5 | more\n";
        let numbered = number_patch(patch);
        assert_eq!(numbered, expected);
        assert!(numbered.ends_with('\n'));
        assert_eq!(printed_added_numbers(&numbered), parse_added_lines(patch));
        assert_eq!(parse_added_lines(patch), BTreeSet::from([4, 5]));
    }

    #[test]
    fn text_before_the_first_hunk_is_unchanged() {
        let numbered = number_patch(PREAMBLE);
        assert!(numbered.starts_with(
            "diff --git a/src/lib.rs b/src/lib.rs\nindex 1111111..2222222 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -3,2 +3,3 @@\n"
        ));
        assert!(numbered.contains("\n+    4 | added"));
    }

    #[test]
    fn hunk_headers_pass_through_unchanged() {
        let numbered = number_patch(MULTI_HUNK);
        let headers: Vec<&str> = numbered
            .lines()
            .filter(|line| line.starts_with("@@"))
            .collect();
        assert_eq!(
            headers,
            vec![
                "@@ -1,4 +1,5 @@",
                "@@ -10,3 +11,4 @@ fn helper()",
                "@@ -40,2 +42,2 @@"
            ]
        );
    }

    #[test]
    fn the_marker_stays_in_column_one_and_the_line_count_is_kept() {
        for patch in all_patches() {
            let numbered = number_patch(patch);
            assert_eq!(numbered.lines().count(), patch.lines().count(), "{patch}");
            let in_hunk_markers = |text: &str| -> Vec<char> {
                let mut in_hunk = false;
                text.lines()
                    .filter_map(|line| {
                        if line.starts_with("@@") {
                            in_hunk = true;
                            return None;
                        }
                        in_hunk.then(|| line.chars().next().unwrap_or(' '))
                    })
                    .collect()
            };
            assert_eq!(
                in_hunk_markers(&numbered),
                in_hunk_markers(patch),
                "{patch}"
            );
        }
    }
}
