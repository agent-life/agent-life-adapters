//! Edits of one level-2 section of a Markdown file.
//!
//! Each function takes the text of the file and returns the new text. All bytes
//! outside the target stay equal. The caller gives `split`, the section
//! splitter of its own export, so a section here is what the export reads as
//! one record. Each function reads its result back with `split`. It fails when
//! the result does not show the new section and all other sections unchanged.

use std::ops::Range;

use anyhow::{bail, Result};
use chrono::{NaiveDate, Utc};

use crate::chunk::MarkdownSection;
use crate::content_hash;

const MARKER: &str = "## ";

/// The heading of a new record whose text has none. The date follows.
const NOTE_HEADING: &str = "## Note ";

/// The section for a new record with the text `content`. When `split` would read
/// more than one record, the headings of the text go down, see
/// [`lower_headings`]. A text that then does not start with a level-2 heading
/// gets one.
pub fn new_section<T>(content: &str, split: impl Fn(&str) -> Vec<T>) -> String {
    with_heading(&lower_headings(content, split))
}

/// The index of the section that already holds the new record `content`: the text
/// itself, or its [`new_section`] from today or from an earlier day.
pub fn find_section<'s, T>(
    sections: impl IntoIterator<Item = &'s str>,
    content: &str,
    split: impl Fn(&str) -> Vec<T>,
) -> Option<usize> {
    let wanted = content_hash(&as_stored(content));
    let lowered = lower_headings(content, split);
    let lowered_hash = content_hash(&lowered);
    sections.into_iter().position(|section| {
        let text = match lowered.starts_with(MARKER) {
            true => Some(section),
            false => note_body(section),
        };
        content_hash(section) == wanted || text.is_some_and(|t| content_hash(t) == lowered_hash)
    })
}

fn with_heading(text: &str) -> String {
    if text.starts_with(MARKER) {
        text.to_string()
    } else {
        format!("{NOTE_HEADING}{}\n{text}", Utc::now().date_naive())
    }
}

/// The stored form of `content`, with all headings one level down when `split`
/// would read more than one record. A level-1 heading at the start then becomes
/// the heading of the record. With a level-1 heading at any other place, all
/// headings go down two levels.
fn lower_headings<T>(content: &str, split: impl Fn(&str) -> Vec<T>) -> String {
    let mut text = as_stored(content);
    for _ in 0..2 {
        // A splitter can drop a heading with no text, so each line gets text below it.
        let probe = with_heading(&text).replace('\n', "\nx\n") + "\nx";
        if split(&probe).len() <= 1 {
            break;
        }
        text = text
            .split('\n')
            .scan(false, |in_fence, line| {
                // The fence rule of `split_markdown_sections`.
                *in_fence ^= line.starts_with("```");
                Some(match *in_fence {
                    true => line.to_string(),
                    false => lower_heading(line),
                })
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    text
}

/// `line` with one more `#` when it is a heading of level 1 to 5. Markdown has no
/// level below 6.
fn lower_heading(line: &str) -> String {
    let marks = line.trim_start_matches(' ');
    let indent = line.len() - marks.len();
    let after = marks.trim_start_matches('#');
    let level = marks.len() - after.len();
    let is_heading = indent < 4 && (after.is_empty() || after.starts_with([' ', '\t']));
    if is_heading && (1..6).contains(&level) {
        format!("{}#{marks}", &line[..indent])
    } else {
        line.to_string()
    }
}

/// The text below a heading that [`new_section`] added.
fn note_body(section: &str) -> Option<&str> {
    let (heading, body) = section.split_once('\n')?;
    let date = heading.strip_prefix(NOTE_HEADING)?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(body)
}

/// The text that an export reads after a write of `text` into a section. The
/// export joins the lines of a section with a line feed. A carriage return at
/// the end of a line does not survive.
pub fn as_stored(text: &str) -> String {
    text.split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replace the text `old` with `new`. White space at the end belongs to the
/// layout of the file and not to the content, so `old` keeps its own.
pub fn replace_text(old: &str, new: &str) -> String {
    format!("{}{}", new.trim_end(), &old[old.trim_end().len()..])
}

/// Replace section `index` of `split(text)`: its heading line and its body.
pub fn replace_section(
    text: &str,
    index: usize,
    new: &str,
    split: impl Fn(&str) -> Vec<MarkdownSection>,
) -> Result<String> {
    let sections = split(text);
    let needs_heading = sections[index].heading.is_some();
    let new = one_section(new, needs_heading, &split)?;
    let range = byte_range(text, &sections[index]);
    let old = &text[range.clone()];

    let result = [
        &text[..range.start],
        &replace_text(old, &new.replace('\n', line_end(old))),
        &text[range.end..],
    ]
    .concat();

    let mut expected = contents(&sections);
    expected[index] = &new;
    check(text, &result, &expected, &split)?;
    Ok(result)
}

/// Add a section at the end. `new` starts with its heading line.
pub fn add_section(
    text: &str,
    new: &str,
    split: impl Fn(&str) -> Vec<MarkdownSection>,
) -> Result<String> {
    let new = one_section(new, true, &split)?;
    let eol = line_end(text);
    // One blank line before the heading.
    let last_line_is_blank = text.lines().last().unwrap_or_default().trim().is_empty();
    let gap = match (text.is_empty() || text.ends_with('\n'), last_line_is_blank) {
        (true, true) => String::new(),
        (true, false) => eol.to_string(),
        (false, _) => eol.repeat(2),
    };
    let result = format!("{text}{gap}{}{eol}", new.replace('\n', eol));

    let sections = split(text);
    let mut expected = contents(&sections);
    expected.push(&new);
    check(text, &result, &expected, &split)?;
    Ok(result)
}

/// Remove section `index` of `split(text)`, with the blank lines at its end.
pub fn remove_section(
    text: &str,
    index: usize,
    split: impl Fn(&str) -> Vec<MarkdownSection>,
) -> Result<String> {
    let sections = split(text);
    let range = byte_range(text, &sections[index]);
    let result = [&text[..range.start], &text[range.end..]].concat();

    let mut expected = contents(&sections);
    expected.remove(index);
    check(text, &result, &expected, &split)?;
    Ok(result)
}

/// The stored form of `new`, when an export reads all of it as one section.
fn one_section(
    new: &str,
    needs_heading: bool,
    split: &impl Fn(&str) -> Vec<MarkdownSection>,
) -> Result<String> {
    let new = as_stored(new.trim_end());
    if new.is_empty() {
        bail!("the new text is empty");
    }
    if needs_heading && !new.starts_with(MARKER) {
        bail!("the new text of a section must start with a level-2 heading (`## `)");
    }
    match split(&new).as_slice() {
        [] => bail!("the new text has a heading but no text below it, so no record would hold it"),
        [section] if section.content == new => Ok(new),
        _ => bail!(
            "the new text has more than one level-2 heading (`## `), so one record cannot hold it"
        ),
    }
}

/// Fails when `split(result)` does not give `expected`, or when `result` ends in
/// an open code fence that `text` did not have: a section that the agent adds
/// later would then become part of the last section.
fn check(
    text: &str,
    result: &str,
    expected: &[&str],
    split: &impl Fn(&str) -> Vec<MarkdownSection>,
) -> Result<()> {
    let sections = split(result);
    let ends_open = |text: &str| split(&format!("{text}\n## End\ntext")).len() == split(text).len();
    if contents(&sections) != trimmed(expected) || (ends_open(result) && !ends_open(text)) {
        bail!(
            "the edit would change how alf reads the other sections of the file; \
             check that each code fence (```) in the text and in the file is closed"
        );
    }
    Ok(())
}

fn contents(sections: &[MarkdownSection]) -> Vec<&str> {
    sections.iter().map(|s| s.content.trim_end()).collect()
}

fn trimmed<'a>(texts: &[&'a str]) -> Vec<&'a str> {
    texts.iter().map(|t| t.trim_end()).collect()
}

/// The bytes of the lines of `section`, with their line ends.
fn byte_range(text: &str, section: &MarkdownSection) -> Range<usize> {
    let offset =
        |lines: usize| -> usize { text.split_inclusive('\n').take(lines).map(str::len).sum() };
    offset(section.line_start - 1)..offset(section.line_end)
}

/// The line end of the first line of `text`.
fn line_end(text: &str) -> &'static str {
    match text.split_inclusive('\n').next() {
        Some(line) if line.ends_with("\r\n") => "\r\n",
        _ => "\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::split_markdown_sections;
    use pretty_assertions::assert_eq;

    fn split(text: &str) -> Vec<MarkdownSection> {
        split_markdown_sections(text, 2, true)
    }

    fn replace(text: &str, index: usize, new: &str) -> Result<String> {
        replace_section(text, index, new, split)
    }

    #[test]
    fn replace_keeps_all_other_bytes() {
        let text = "# Title\n\nintro \n\n## A\none\n\n\n## Empty\n\n## B\ntwo";
        assert_eq!(
            replace(text, 1, "## New\nx\ny\n").unwrap(),
            "# Title\n\nintro \n\n## New\nx\ny\n\n\n## Empty\n\n## B\ntwo"
        );
        // The last section: no line feed at the end, before and after.
        assert_eq!(
            replace(text, 2, "## B\nnew\n\n").unwrap(),
            "# Title\n\nintro \n\n## A\none\n\n\n## Empty\n\n## B\nnew"
        );
        // The text before the first heading.
        assert_eq!(
            replace(text, 0, "# Other").unwrap_err().to_string(),
            "the new text has a heading but no text below it, so no record would hold it"
        );
        assert_eq!(
            replace(text, 0, "other").unwrap(),
            "other \n\n## A\none\n\n\n## Empty\n\n## B\ntwo"
        );
    }

    #[test]
    fn replace_uses_the_line_ends_of_the_section() {
        // Mixed line ends: the first section has CRLF, the second has LF.
        let text = "## A\r\none\r\n\r\n## B\ntwo\n\n## C\r\nthree\n";
        assert_eq!(
            replace(text, 0, "## A\nx\ny").unwrap(),
            "## A\r\nx\r\ny\r\n\r\n## B\ntwo\n\n## C\r\nthree\n"
        );
        assert_eq!(
            replace(text, 1, "## B\r\nx\r\r\ny\r\n").unwrap(),
            "## A\r\none\r\n\r\n## B\nx\ny\n\n## C\r\nthree\n"
        );
    }

    #[test]
    fn byte_order_mark_is_part_of_the_first_section() {
        // The splitter reads a heading after the mark as text.
        let text = "\u{feff}## A\none\n\n## B\ntwo\n";
        assert_eq!(split(text)[0].heading, None);
        assert_eq!(
            replace(text, 1, "## B\nnew").unwrap(),
            "\u{feff}## A\none\n\n## B\nnew\n"
        );
        assert_eq!(
            replace(text, 0, "\u{feff}## A\nnew").unwrap(),
            "\u{feff}## A\nnew\n\n## B\ntwo\n"
        );
    }

    #[test]
    fn headings_in_a_code_fence_are_text() {
        let text = "## A\n```\n## not a heading\n```\n\n## B\ntwo\n";
        let new = "## A\n```\n## other\n```";
        assert_eq!(
            replace(text, 0, new).unwrap(),
            "## A\n```\n## other\n```\n\n## B\ntwo\n"
        );
        assert_eq!(remove_section(text, 0, split).unwrap(), "## B\ntwo\n");
    }

    #[test]
    fn replace_refuses_a_text_that_one_record_cannot_hold() {
        let text = "## A\none\n\n## B\ntwo\n";
        for (new, reason) in [
            ("", "is empty"),
            (" \n", "is empty"),
            ("## A", "no text below it"),
            ("## A\n\n", "no text below it"),
            ("no heading", "must start with a level-2 heading"),
            ("\n## A\nx", "must start with a level-2 heading"),
            ("### A\nx", "must start with a level-2 heading"),
            ("## A\nx\n\n## C\ny", "more than one level-2 heading"),
            ("## Empty\n\n## A\nx", "more than one level-2 heading"),
            ("## A\n```\nopen", "check that each code fence"),
        ] {
            for index in [0, 1] {
                let error = replace(text, index, new).unwrap_err().to_string();
                assert!(error.contains(reason), "{new:?} at {index}: {error}");
            }
        }
    }

    #[test]
    fn add_puts_the_section_at_the_end() {
        let add = |text: &str| add_section(text, "## N\nx\ny", split).unwrap();
        assert_eq!(add(""), "## N\nx\ny\n");
        assert_eq!(add("# T\n"), "# T\n\n## N\nx\ny\n");
        assert_eq!(add("## A\none"), "## A\none\n\n## N\nx\ny\n");
        assert_eq!(add("## A\none\n"), "## A\none\n\n## N\nx\ny\n");
        assert_eq!(add("## A\none\n\n"), "## A\none\n\n## N\nx\ny\n");
        assert_eq!(
            add("## A\r\none\r\n"),
            "## A\r\none\r\n\r\n## N\r\nx\r\ny\r\n"
        );
        assert!(add_section("## A\n```\nopen\n", "## N\nx", split).is_err());
        assert!(add_section("", "no heading", split).is_err());
    }

    /// The new section of `content`, with `<date>` for the date of today.
    fn section(content: &str) -> String {
        let section = new_section(content, split);
        // Each new section is one record, and the second run finds it.
        let text = add_section("## Old\ntext\n", &section, split).unwrap();
        let records = split(&text);
        assert_eq!(records.len(), 2, "{content:?}");
        let texts = || records.iter().map(|r| r.content.as_str());
        assert_eq!(find_section(texts(), content, split), Some(1));
        section.replace(&Utc::now().date_naive().to_string(), "<date>")
    }

    #[test]
    fn new_section_keeps_a_text_that_is_one_record() {
        for text in [
            "## A\none\n\n### B\ntwo",
            "## A\n```\n## code\n```\n# B\ntwo",
        ] {
            assert_eq!(section(text), text);
        }
        for text in ["one", "# A\none\n\n### B\ntwo", "### A\none"] {
            assert_eq!(section(text), format!("## Note <date>\n{text}"));
        }
        // Not a record: `add_section` refuses it.
        assert_eq!(new_section("## A\n", split), "## A\n");
    }

    #[test]
    fn new_section_lowers_the_headings_of_a_text_that_splits() {
        for (text, expected) in [
            (
                "## A\none\n\n### B\ntwo\n\n## C ##\nthree",
                "## Note <date>\n### A\none\n\n#### B\ntwo\n\n### C ##\nthree",
            ),
            ("intro\n\n## A\none", "## Note <date>\nintro\n\n### A\none"),
            // The level-1 heading at the start becomes the heading of the record.
            (
                "# T\n\nintro\n\n## A\none\n\n## B\ntwo",
                "## T\n\nintro\n\n### A\none\n\n### B\ntwo",
            ),
            // Two level-1 headings, or one that is not at the start.
            (
                "# T\n## A\none\n# U\n## B\ntwo",
                "## Note <date>\n### T\n#### A\none\n### U\n#### B\ntwo",
            ),
            (
                "## A\none\n## B\ntwo\n# C\nthree",
                "## Note <date>\n#### A\none\n#### B\ntwo\n### C\nthree",
            ),
            // Headings with no text below them.
            ("## A\n\n## B\ntwo", "## Note <date>\n### A\n\n### B\ntwo"),
            ("## A\n## B", "## Note <date>\n### A\n### B"),
            // Level 6 stays.
            (
                "## A\n##### E\n###### F\n####### G\n## B\n",
                "## Note <date>\n### A\n###### E\n###### F\n####### G\n### B\n",
            ),
            // Headings that the splitter does not know, and lines that are no headings.
            (
                "## A\n  ## B\n##\tC\n##\n    ## D\n#tag\n> ## E\n## F",
                "## Note <date>\n### A\n  ### B\n###\tC\n###\n    ## D\n#tag\n> ## E\n### F",
            ),
            // An underlined heading stays as it is.
            (
                "T\n===\n## A\none\n\nU\n---\n## B",
                "## Note <date>\nT\n===\n### A\none\n\nU\n---\n### B",
            ),
            (
                "## A\r\none\r\n\r\n## B\r\ntwo\r\n",
                "## Note <date>\n### A\none\n\n### B\ntwo\n",
            ),
        ] {
            assert_eq!(section(text), expected);
        }
    }

    #[test]
    fn new_section_does_not_change_a_code_fence() {
        assert_eq!(
            section("## A\n```sh\n# one\n## two\n```\n## B\n```\n## three\n```"),
            "## Note <date>\n### A\n```sh\n# one\n## two\n```\n### B\n```\n## three\n```"
        );
        // An open fence.
        let open = new_section("## A\none\n## B\n```\n## two", split);
        assert!(add_section("", &open, split).is_err());
        // A splitter with no fence rule still splits at the line in the fence. The
        // code stays, so `add_section` refuses the text.
        let plain = |text: &str| split_markdown_sections(text, 2, false);
        let code = new_section("## A\n```\n## code\n```\n## B\ntwo", plain);
        assert!(code.contains("\n```\n## code\n```\n"), "{code}");
        assert!(add_section("", &code, plain).is_err());
    }

    #[test]
    fn find_section_knows_only_the_stored_form() {
        let find = |stored: &str, content| find_section([stored], content, split);
        let two = "## A\none\n\n## B\ntwo";
        let lowered = "### A\none\n\n### B\ntwo";
        let note = format!("## Note 2020-01-31\n{lowered}");
        assert_eq!(find(&note, two), Some(0));
        assert_eq!(find("## T\n### A\none", "# T\r\n## A\r\none\r\n"), Some(0));
        for (stored, content) in [
            // Another text, another order, and other headings.
            (note.as_str(), "## A\none\n\n## B\nthree"),
            (note.as_str(), "## B\ntwo\n\n## A\none"),
            (note.as_str(), "## A\none\n\n### B\ntwo"),
            // A record with these headings that is not a new section of the text.
            (lowered, two),
            (&format!("## Notes\n{lowered}"), two),
            ("## Note 2020-01-31\n## T\n### A\none", "# T\n## A\none"),
            ("## Note 2020-01-31\none", "## Note 2020-02-01\none"),
        ] {
            assert_eq!(find(stored, content), None, "{stored:?} {content:?}");
        }
    }

    #[test]
    fn remove_takes_only_the_section() {
        let text = "# T\n\n## A\none\n\n## B\ntwo\n\n## A\none";
        assert_eq!(
            remove_section(text, 0, split).unwrap(),
            "# T\n\n## B\ntwo\n\n## A\none"
        );
        assert_eq!(
            remove_section(text, 2, split).unwrap(),
            "# T\n\n## A\none\n\n## B\ntwo\n\n"
        );
        assert_eq!(remove_section("## A\none\n", 0, split).unwrap(), "");
    }

    #[test]
    fn works_with_a_splitter_that_ignores_fences() {
        let plain = |text: &str| split_markdown_sections(text, 2, false);
        let text = "## A\n```\n## B\ntwo\n";
        assert_eq!(
            replace_section(text, 0, "## A\n```\nx", plain).unwrap(),
            "## A\n```\nx\n## B\ntwo\n"
        );
        assert!(add_section(text, "## C\nthree", plain).is_ok());
    }
}
