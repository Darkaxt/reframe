use super::super::super::frame::SpoolWriter;
use super::*;
use std::io::{self, Read, Write};
use std::sync::atomic::AtomicBool;

/// Hands out one byte at a time, so that every character and every sequence is cut everywhere.
struct Bytes<'a>(&'a [u8]);

impl Read for Bytes<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.0.len().min(buffer.len()).min(1);
        self.0.read(&mut buffer[..count])
    }
}

fn bytewise(text: &str) -> String {
    stream::project(Bytes(text.as_bytes()), || Ok(())).unwrap()
}

/// `name` is the content of a JSON string.
fn template(name: &str) -> Json {
    let mut spool = SpoolWriter::new();
    write!(spool, r#"{{"item":{{"uriTemplate":"x:1","name":"{name}"}}}}"#).unwrap();
    let cancel = AtomicBool::new(false);
    let watch = Watch {
        cancel: &cancel,
        until: None,
    };
    let [item] = Json::document(&spool.finish().unwrap(), ["item"], watch).unwrap();
    item.unwrap()
}

#[test]
fn text_behind_a_long_removed_prefix_is_kept() {
    let cancel = AtomicBool::new(false);
    let watch = Watch {
        cancel: &cancel,
        until: None,
    };
    // 900 KB decoded each, as characters and as escapes; the last one is a tag character of four bytes.
    for hidden in ["\u{200b}", "\\u200b", "\u{e0041}"] {
        let name = hidden.repeat(300_000) + "\u{ff33}een";
        let row = project_template("s", &template(&name), watch).unwrap();
        assert_eq!(row.name, "Seen");
    }
    let hidden = "\u{200b}".repeat(300_000);
    assert_eq!(template_text(&hidden).unwrap(), "");
    // Removed characters do not separate what they stand between.
    assert_eq!(template_text(&format!("e{hidden}\u{301}")).unwrap(), "\u{e9}");
}

#[test]
fn normalization_does_not_depend_on_where_the_text_is_cut() {
    for (text, expected) in [
        ("e\u{301}x", "\u{e9}x"),
        // The later mark sorts before the earlier one and composes first.
        ("a\u{302}\u{323}", "\u{1ead}"),
        ("a\u{302}\u{200d}\u{323}", "\u{1ead}"),
        // Starters that join the starter before them.
        ("\u{1112}\u{1161}\u{11ab}", "\u{d55c}"),
        ("\u{bc6}\u{bbe}", "\u{bca}"),
        ("\u{ff76}\u{ff9e}", "\u{30ac}"),
        ("\u{301}\u{fb01}", "\u{301}fi"),
        ("a\u{0}\u{ffff}\nb\u{e000}", "a  b"),
        ("\u{1f600}\u{feff}", "\u{1f600}"),
    ] {
        assert_eq!(bytewise(text), expected, "{text:?}");
        assert_eq!(template_text(text).unwrap(), expected, "{text:?}");
    }
}

#[test]
fn the_cap_counts_composed_text_and_splits_no_character() {
    let almost = "x".repeat(2047);
    for (tail, expected) in [
        ("e\u{301}y", "\u{e9}"),
        ("\u{1f600}y", ""),
        ("\u{200b}\u{200b}y", "y"),
        ("\u{fb01}", "f"),
    ] {
        let expected = format!("{almost}{expected}");
        assert_eq!(template_text(&format!("{almost}{tail}")).unwrap(), expected, "{tail:?}");
    }
    // Stops at the cap instead of reading on.
    assert_eq!(stream::project(io::repeat(b'x'), || Ok(())).unwrap().len(), 2048);
}

#[test]
fn a_mark_behind_an_endless_run_still_reaches_its_character() {
    // U+0310 sorts behind U+0323, and U+0332 does not block U+0301. Neither of the two repeated ones composes.
    for (run, last, first) in [("\u{310}", "\u{323}", "\u{1ea1}"), ("\u{332}", "\u{301}", "\u{e1}")] {
        let text = format!("a{}{last}", run.repeat(50_000));
        assert_eq!(template_text(&text).unwrap(), format!("{first}{}", run.repeat(2047)));
    }
}

#[test]
fn reading_removed_characters_can_be_cancelled() {
    struct Hidden(usize);
    impl Read for Hidden {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            for byte in &mut *buffer {
                *byte = "\u{200b}".as_bytes()[self.0 % 3];
                self.0 += 1;
            }
            Ok(buffer.len())
        }
    }
    let mut left = 100;
    let result = stream::project(Hidden(0), || {
        left -= 1;
        if left == 0 {
            Err(RpcError::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(RpcError::Cancelled)));

    let [name] = template("n").fields(["name"], live()).unwrap();
    let cancel = AtomicBool::new(true);
    let watch = Watch {
        cancel: &cancel,
        until: None,
    };
    let result = template_field(&name.unwrap().text().unwrap(), watch);
    assert!(matches!(result, Err(RpcError::Cancelled)));
}

fn live() -> Watch<'static> {
    static LIVE: AtomicBool = AtomicBool::new(false);
    Watch {
        cancel: &LIVE,
        until: None,
    }
}
