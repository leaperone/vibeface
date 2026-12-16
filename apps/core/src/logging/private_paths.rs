use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const PLACEHOLDER: &str = "[local-path]";

#[derive(Default)]
struct Bucket {
    offsets: Vec<usize>,
    can_match_marker: bool,
}

#[derive(Default)]
pub(super) struct PrivatePaths {
    // Offsets into this append-only string also give the original registration order.
    data: String,
    buckets: BTreeMap<Reverse<usize>, Bucket>,
    has_escapes: bool,
    // Only rejects impossible starts. Every hit still requires a full byte comparison.
    prefix_bits: [u64; 32],
}

impl PrivatePaths {
    pub(super) fn add_path(&mut self, path: &Path) {
        self.insert_raw_and_json(path.to_string_lossy().trim_end_matches('/'));
        let mut parts = path.components();
        if matches!(
            parts.nth(1).and_then(|p| p.as_os_str().to_str()),
            Some("Users" | "home")
        ) && parts.next().is_some()
        {
            let home = path.components().take(3).collect::<PathBuf>();
            self.insert_raw_and_json(&home.to_string_lossy());
        }
    }

    fn insert_raw_and_json(&mut self, value: &str) {
        let escapes = value.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\');
        self.insert_literal(value);
        if escapes {
            self.has_escapes = true;
            let encoded = serde_json::to_string(value).expect("string serializes to json");
            // Strip only outer JSON quotes so a trailing escaped quote (`\"`) stays intact.
            self.insert_literal(&encoded[1..encoded.len() - 1]);
        }
    }

    fn insert_literal(&mut self, literal: &str) {
        let len = literal.len();
        if len <= 1 {
            return;
        }
        let bytes = literal.as_bytes();
        let bucket = self.buckets.entry(Reverse(len)).or_default();
        let offsets = &mut bucket.offsets;
        let data = self.data.as_bytes();
        let Err(at) = offsets.binary_search_by(|&o| data[o..o + len].cmp(bytes)) else {
            return;
        };
        let offset = self.data.len();
        if self.data.capacity() - offset < len {
            self.data.reserve_exact(len + offset / 16);
        }
        self.data.push_str(literal);
        if offsets.len() == offsets.capacity() {
            offsets.reserve_exact(1 + offsets.len() / 8);
        }
        offsets.insert(at, offset);
        bucket.can_match_marker |= literal.contains(['[', ']']);
        let (word, mask) = prefix_bit(&bytes[..len.min(4)]);
        self.prefix_bits[word] |= mask;
    }

    fn has_prefix(&self, prefix: &[u8]) -> bool {
        let (word, mask) = prefix_bit(prefix);
        self.prefix_bits[word] & mask != 0
    }

    // A debug field can already contain an escaped path before the record is serialized.
    // Match inside strings so a raw quote cannot consume the closing JSON delimiter.
    pub(super) fn redact_record<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if !self.has_escapes {
            return self.redact(text);
        }
        #[derive(serde::Deserialize)]
        struct Field<'a>(#[serde(borrow)] Cow<'a, str>);

        let mut out = String::new();
        let mut copied = 0;
        let mut pos = 0;
        while let Some(next) = text[pos..].find('"') {
            let start = pos + next;
            let mut fields =
                serde_json::Deserializer::from_str(&text[start..]).into_iter::<Field>();
            let Some(Ok(Field(value))) = fields.next() else {
                // A malformed record must not pass through with unredacted fields.
                return Cow::Borrowed("");
            };
            pos = start + fields.byte_offset();
            if let Cow::Owned(redacted) = self.redact(&value) {
                out.push_str(&text[copied..start]);
                out.push_str(&serde_json::to_string(&redacted).expect("string serializes to json"));
                copied = pos;
            }
        }
        if copied == 0 {
            return Cow::Borrowed(text);
        }
        out.push_str(&text[copied..]);
        Cow::Owned(out)
    }

    pub(super) fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let Some((&Reverse(min_len), _)) = self.buckets.last_key_value() else {
            return Cow::Borrowed(text);
        };
        if text.len() < min_len
            || (min_len >= 4
                && !candidate_starts(text)
                    .take_while(|&p| p <= text.len() - min_len)
                    .any(|p| self.has_prefix(&text.as_bytes()[p..p + 4])))
        {
            return Cow::Borrowed(text);
        }
        let data = self.data.as_bytes();
        let mut cow = Cow::Borrowed(text);
        let mut hits = Vec::new();
        for (&Reverse(len), bucket) in &self.buckets {
            let offsets = &bucket.offsets;
            let mut min_offset = 0;
            while cow.len() >= len {
                hits.clear();
                // A long line can have many more separators than registered paths.
                if offsets.len() <= 16 && cow.len() >= 256 {
                    hits.extend(offsets.iter().copied().filter(|&off| {
                        off >= min_offset && cow.contains(&self.data[off..off + len])
                    }));
                } else {
                    let bytes = cow.as_bytes();
                    for p in candidate_starts(&cow).take_while(|&p| p <= bytes.len() - len) {
                        let slice = &bytes[p..p + len];
                        if self.has_prefix(&slice[..len.min(4)])
                            && let Ok(i) =
                                offsets.binary_search_by(|&o| data[o..o + len].cmp(slice))
                            && offsets[i] >= min_offset
                            && hits.last() != Some(&offsets[i])
                        {
                            hits.push(offsets[i]);
                        }
                    }
                }
                if hits.is_empty() {
                    break;
                }
                hits.sort_unstable();
                hits.dedup();
                // New matches across a replacement must include one of its brackets.
                if bucket.can_match_marker {
                    hits.truncate(1);
                }
                for &off in &hits {
                    cow = Cow::Owned(cow.replace(&self.data[off..off + len], PLACEHOLDER));
                    min_offset = off + len;
                }
                if !bucket.can_match_marker {
                    break;
                }
            }
        }
        cow
    }
}

fn prefix_bit(prefix: &[u8]) -> (usize, u64) {
    let h = prefix.iter().fold(0x811c_9dc5u32, |h, &b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    (((h as usize) & 2047) >> 6, 1u64 << (h & 63))
}

#[cfg(unix)]
fn candidate_starts(text: &str) -> impl Iterator<Item = usize> {
    text.match_indices('/').map(|(pos, _)| pos)
}

#[cfg(not(unix))]
fn candidate_starts(text: &str) -> impl Iterator<Item = usize> {
    text.char_indices().map(|(pos, _)| pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(pats: &[&str]) -> PrivatePaths {
        let mut reg = PrivatePaths::default();
        pats.iter().for_each(|p| reg.insert_raw_and_json(p));
        reg
    }

    #[test]
    fn same_length_overlap_and_marker_cascade() {
        let fwd = build(&["/abc/def", "/def/ghi"]);
        assert_eq!(fwd.redact("/abc/def/ghi"), "[local-path]/ghi");
        let long = format!("{}{}", "text ".repeat(100), "/abc/def/ghi");
        assert_eq!(fwd.redact(&long), long.replace("/abc/def", PLACEHOLDER));
        let mut rev = build(&["/def/ghi", "/abc/def", "/def/ghi"]);
        assert_eq!(rev.redact("/abc/def/ghi"), "/abc[local-path]");
        rev.insert_raw_and_json("/abc/def/ghi");
        assert_eq!(rev.redact("/abc/def/ghi"), "[local-path]");
        let cross = build(&["/a[local-path]/b", "/secret/very/long/path"]);
        assert_eq!(cross.redact("/a/secret/very/long/path/b"), "[local-path]");
        let later = build(&["/aaaaaaaaaaaa", "/[local-path]"]);
        assert_eq!(later.redact("//aaaaaaaaaaaa"), "[local-path]");
        let earlier = build(&["/[local-path]", "/aaaaaaaaaaaa"]);
        assert_eq!(earlier.redact("//aaaaaaaaaaaa"), "/[local-path]");
    }

    #[test]
    fn many_equal_length_matches_keep_the_registration_order() {
        let mut reg = build(&["/aaa/bbb", "/bbb/ccc"]);
        let mut parts = vec!["/aaa/bbb/ccc".to_owned()];
        for i in 0..64 {
            let path = format!("/dir{i:04}");
            reg.insert_raw_and_json(&path);
            parts.push(path);
        }
        parts.push("/dir0000".to_owned());
        let expected = format!("[local-path]/ccc{}", " [local-path]".repeat(65));
        assert_eq!(reg.redact(&parts.join(" ")), expected);
    }

    #[test]
    fn an_escaped_form_can_also_be_a_raw_path() {
        for paths in [[r"/a\\b", r"/a\b"], [r"/a\b", r"/a\\b"]] {
            let reg = build(&paths);
            for path in paths {
                assert_eq!(reg.redact(path), PLACEHOLDER);
                let json = serde_json::to_string(path).unwrap();
                assert_eq!(reg.redact_record(&json), r#""[local-path]""#);
            }
        }
    }

    #[test]
    fn mixed_widths_dedup_without_growth_and_retains_oldest() {
        let mut reg = PrivatePaths::default();
        let paths: Vec<_> = (0..256)
            .flat_map(|i| {
                [
                    format!("/srv/p{i:04}/{}", "x".repeat(i % 29 + 1)),
                    format!("/srv/q{i:04}/\"d{}\"", i % 11),
                ]
            })
            .collect();
        paths.iter().for_each(|p| reg.insert_raw_and_json(p));
        let stats = |r: &PrivatePaths| {
            let (n, cap) = r.buckets.values().fold((0, 0), |(n, c), b| {
                (n + b.offsets.len(), c + b.offsets.capacity())
            });
            (r.data.len(), r.data.capacity(), n, cap)
        };
        let before = stats(&reg);
        assert!(reg.buckets.len() > 20 && before.2 == 256 * 3);
        paths.iter().for_each(|p| reg.insert_raw_and_json(p));
        assert_eq!(stats(&reg), before);
        for i in [0, 128, 255] {
            let line = format!("中文 {}/s {}", paths[i * 2], paths[i * 2 + 1]);
            let expected = "中文 [local-path]/s [local-path]";
            assert_eq!(reg.redact(&line), expected);
            let json = serde_json::to_string(&line).unwrap();
            let scrubbed = reg.redact_record(&json);
            assert_eq!(serde_json::from_str::<String>(&scrubbed).unwrap(), expected);
        }
        let miss = reg.redact("中文🚀/srv/miss/路径");
        assert!(matches!(miss, Cow::Borrowed(_)));
    }
}
