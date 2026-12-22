//! The two tokenizers the CLIP text encoders need, read from the
//! `tokenizer.json` published beside each model.
//!
//! Written here rather than taken from the `tokenizers` crate, which brings
//! some eighty further crates for two algorithms of a page each. The tests
//! compare with ids that crate's Python build produced.

use std::collections::HashMap;
use std::io::Read;

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

/// Longest word WordPiece looks up; longer ones are unknown, as in BERT.
const MAX_WORD_CHARS: usize = 100;

/// Merges CLIP uses of the longer list it ships with.
const CLIP_MERGES: usize = 49_152 - 256 - 2;
/// The list is 3 MB unpacked; more is not the list.
const MAX_MERGES_BYTES: u64 = 16 * 1024 * 1024;

pub enum Tokenizer {
    /// OpenAI CLIP's byte-level BPE.
    Bpe(Box<Bpe>),
    /// BERT's WordPiece, case kept (the multilingual encoder).
    WordPiece(WordPiece),
}

pub struct Bpe {
    vocab: HashMap<String, i64>,
    ranks: HashMap<(String, String), usize>,
    bytes: [char; 256],
    start: i64,
    end: i64,
}

pub struct WordPiece {
    vocab: HashMap<String, i64>,
    unknown: i64,
    start: i64,
    end: i64,
    pad: i64,
}

/// Token ids and attention mask, both exactly the asked length.
#[derive(Debug, PartialEq)]
pub struct Encoded {
    pub ids: Vec<i64>,
    pub mask: Vec<i64>,
}

impl Tokenizer {
    /// Either format the models come with: `tokenizer.json`, or OpenAI's
    /// gzipped list of merges.
    pub fn from_file(bytes: &[u8]) -> Result<Self, String> {
        if bytes.starts_with(&[0x1f, 0x8b]) {
            let mut merges = String::new();
            flate2::read::GzDecoder::new(bytes)
                .take(MAX_MERGES_BYTES)
                .read_to_string(&mut merges)
                .map_err(|e| format!("CLIP merges: {e}"))?;
            Ok(Self::Bpe(Box::new(Bpe::from_merges(&merges))))
        } else {
            Self::from_json(bytes)
        }
    }

    fn from_json(json: &[u8]) -> Result<Self, String> {
        let root: Value =
            serde_json::from_slice(json).map_err(|e| format!("tokenizer.json: {e}"))?;
        let model = &root["model"];
        let vocab: HashMap<String, i64> = model["vocab"]
            .as_object()
            .ok_or("tokenizer.json has no model.vocab")?
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_i64()?)))
            .collect();
        let id = |token: &str| {
            vocab
                .get(token)
                .copied()
                .ok_or_else(|| format!("tokenizer.json has no {token} token"))
        };
        if let Some(merges) = model["merges"].as_array() {
            let ranks = merges
                .iter()
                .enumerate()
                .filter_map(|(rank, m)| Some((merge_pair(m)?, rank)))
                .collect();
            Ok(Self::Bpe(Box::new(Bpe {
                start: id("<|startoftext|>")?,
                end: id("<|endoftext|>")?,
                ranks,
                bytes: byte_alphabet(),
                vocab,
            })))
        } else {
            Ok(Self::WordPiece(WordPiece {
                unknown: id("[UNK]")?,
                start: id("[CLS]")?,
                end: id("[SEP]")?,
                pad: id("[PAD]")?,
                vocab,
            }))
        }
    }

    /// Encode `text`, cut to `len` tokens and padded to it.
    pub fn encode(&self, text: &str, len: usize) -> Encoded {
        let (start, end, pad, body) = match self {
            Self::Bpe(t) => (t.start, t.end, t.end, t.tokens(text)),
            Self::WordPiece(t) => (t.start, t.end, t.pad, t.tokens(text)),
        };
        let mut ids = Vec::with_capacity(len);
        ids.push(start);
        ids.extend(body.into_iter().take(len.saturating_sub(2)));
        ids.push(end);
        let used = ids.len();
        ids.resize(len, pad);
        let mask = (0..len).map(|i| i64::from(i < used)).collect();
        Encoded { ids, mask }
    }
}

/// `"a b"` in older files, `["a", "b"]` in newer ones.
fn merge_pair(v: &Value) -> Option<(String, String)> {
    match v {
        Value::String(s) => {
            let (a, b) = s.split_once(' ')?;
            Some((a.to_owned(), b.to_owned()))
        }
        Value::Array(p) => Some((
            p.first()?.as_str()?.to_owned(),
            p.get(1)?.as_str()?.to_owned(),
        )),
        _ => None,
    }
}

/// GPT-2's printable stand-in for each byte.
fn byte_alphabet() -> [char; 256] {
    let mut table = ['\0'; 256];
    let mut next = 256u32;
    for b in 0..=255u8 {
        let printable = matches!(b, b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF);
        table[b as usize] = if printable {
            char::from(b)
        } else {
            let c = char::from_u32(next).unwrap_or('\0');
            next += 1;
            c
        };
    }
    table
}

impl Bpe {
    /// OpenAI's own numbering: the bytes, the bytes ending a word, one
    /// token per merge, the two markers.
    fn from_merges(list: &str) -> Self {
        let bytes = byte_alphabet();
        let merges: Vec<(String, String)> = list
            .lines()
            .skip(1)
            .take(CLIP_MERGES)
            .filter_map(|l| l.split_once(' '))
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        // Printable bytes come first, the stand-ins after them.
        let mut alphabet = bytes.to_vec();
        alphabet.sort_unstable();
        let words = alphabet
            .iter()
            .map(char::to_string)
            .chain(alphabet.iter().map(|c| format!("{c}</w>")))
            .chain(merges.iter().map(|(a, b)| format!("{a}{b}")));
        let vocab: HashMap<String, i64> = words.zip(0..).collect();
        let start = 2 * 256 + merges.len() as i64;
        Self {
            vocab,
            ranks: merges.into_iter().zip(0..).collect(),
            bytes,
            start,
            end: start + 1,
        }
    }

    fn tokens(&self, text: &str) -> Vec<i64> {
        let clean: String = text.nfc().collect::<String>().to_lowercase();
        split_clip(&clean)
            .into_iter()
            .flat_map(|w| self.word(&w))
            .collect()
    }

    fn word(&self, word: &str) -> Vec<i64> {
        let mut parts: Vec<String> = word
            .bytes()
            .map(|b| self.bytes[b as usize].to_string())
            .collect();
        if let Some(last) = parts.last_mut() {
            last.push_str("</w>");
        }
        loop {
            let best = parts
                .windows(2)
                .enumerate()
                .filter_map(|(i, w)| {
                    let rank = self.ranks.get(&(w[0].clone(), w[1].clone()))?;
                    Some((*rank, i))
                })
                .min();
            let Some((_, i)) = best else { break };
            let right = parts.remove(i + 1);
            parts[i].push_str(&right);
        }
        parts
            .iter()
            .map(|p| self.vocab.get(p).copied().unwrap_or(self.end))
            .collect()
    }
}

/// CLIP's split pattern: English contractions, runs of letters, single
/// digits, runs of anything else that is not white space.
fn split_clip(text: &str) -> Vec<String> {
    #[derive(PartialEq, Clone, Copy)]
    enum Kind {
        Letter,
        Other,
    }
    let mut out: Vec<String> = Vec::new();
    let mut run: Option<Kind> = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '\''
            && let Some(s) = ["'s", "'t", "'re", "'ve", "'m", "'ll", "'d"]
                .iter()
                .find(|s| rest.starts_with(**s))
            // The pattern is tried at the start of a token only: inside a
            // run of punctuation the quote belongs to the run.
            && run != Some(Kind::Other)
        {
            out.push((*s).to_owned());
            rest = &rest[s.len()..];
            run = None;
            continue;
        }
        rest = &rest[c.len_utf8()..];
        let kind = if c.is_whitespace() {
            run = None;
            continue;
        } else if c.is_alphabetic() {
            Kind::Letter
        } else if c.is_numeric() {
            out.push(c.to_string());
            run = None;
            continue;
        } else {
            Kind::Other
        };
        match out.last_mut() {
            Some(word) if run == Some(kind) => word.push(c),
            _ => out.push(c.to_string()),
        }
        run = Some(kind);
    }
    out
}

impl WordPiece {
    fn tokens(&self, text: &str) -> Vec<i64> {
        split_bert(text)
            .into_iter()
            .flat_map(|w| self.word(&w))
            .collect()
    }

    fn word(&self, word: &str) -> Vec<i64> {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() > MAX_WORD_CHARS {
            return vec![self.unknown];
        }
        let mut out = Vec::new();
        let mut from = 0;
        while from < chars.len() {
            let hit = (from + 1..=chars.len()).rev().find_map(|to| {
                let mut piece = String::from(if from > 0 { "##" } else { "" });
                piece.extend(&chars[from..to]);
                Some((to, *self.vocab.get(&piece)?))
            });
            let Some((to, id)) = hit else {
                return vec![self.unknown];
            };
            out.push(id);
            from = to;
        }
        out
    }
}

/// BERT's pre-tokenizer: white space separates, punctuation and CJK
/// characters stand alone, control characters vanish.
fn split_bert(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut open = false;
    for c in text.chars() {
        if c.is_whitespace() {
            open = false;
        } else if c.is_control() || c == '\u{FFFD}' {
        } else if is_punctuation(c) || is_cjk(c) {
            out.push(c.to_string());
            open = false;
        } else if open && let Some(word) = out.last_mut() {
            word.push(c);
        } else {
            out.push(c.to_string());
            open = true;
        }
    }
    out
}

fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c, '¡' | '§' | '«' | '¶' | '·' | '»' | '¿'
            | '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205E}' | '\u{3001}'..='\u{3003}'
            | '\u{3008}'..='\u{3011}')
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{2A6DF}' | '\u{2A700}'..='\u{2B81F}' | '\u{2B820}'..='\u{2CEAF}'
        | '\u{2F800}'..='\u{2FA1F}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_words_split_like_the_reference_pattern() {
        assert_eq!(
            split_clip("a dog's 2 toys, isn't it?!"),
            ["a", "dog", "'s", "2", "toys", ",", "isn", "'t", "it", "?!"]
        );
        assert_eq!(split_clip("b2b 1999"), ["b", "2", "b", "1", "9", "9", "9"]);
    }

    #[test]
    fn bpe_merges_by_rank_and_pads_with_the_end_token() {
        let json = br#"{"model":{"vocab":{"d":1,"o":2,"g</w>":3,"do":4,"dog</w>":5,
            "<|startoftext|>":8,"<|endoftext|>":9},
            "merges":["d o",["do","g</w>"]]}}"#;
        let t = Tokenizer::from_json(json).unwrap();
        assert_eq!(
            t.encode("Dog", 5),
            Encoded {
                ids: vec![8, 5, 9, 9, 9],
                mask: vec![1, 1, 1, 0, 0]
            }
        );
    }

    #[test]
    fn openai_merges_number_the_tokens_as_clip_does() {
        let bpe = Bpe::from_merges("#version: 0.2\nd o\ndo g</w>");
        // '!' is 0, 'a' 64, '!</w>' 256; the merges follow the 512 bytes.
        assert_eq!(bpe.tokens("! dog a"), [256, 513, 256 + 64]);
        assert_eq!((bpe.start, bpe.end), (514, 515));
    }

    #[test]
    fn wordpiece_takes_the_longest_piece_and_keeps_case() {
        let json = br###"{"model":{"vocab":{"[PAD]":0,"[UNK]":1,"[CLS]":2,"[SEP]":3,
            "Hund":4,"##e":5,"##n":6,"am":7,"Strand":8,"!":9}}}"###;
        let t = Tokenizer::from_json(json).unwrap();
        assert_eq!(
            t.encode("Hunde am Strand!", 8).ids,
            [2, 4, 5, 7, 8, 9, 3, 0]
        );
        assert_eq!(t.encode("hund", 4).ids, [2, 1, 3, 0]);
        // Cut to length, the end token stays.
        assert_eq!(t.encode("Hunde am Strand!", 4).ids, [2, 4, 5, 3]);
    }

    #[test]
    fn a_file_without_the_special_tokens_is_refused() {
        assert!(Tokenizer::from_json(br#"{"model":{"vocab":{"a":1}}}"#).is_err());
        assert!(Tokenizer::from_json(b"{}").is_err());
    }
}
