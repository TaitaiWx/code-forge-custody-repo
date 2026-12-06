use std::{iter::Peekable, str::Chars};

use super::workflow::PlanBudget;

pub(super) struct ComponentGlob {
    chunks: Vec<Chunk>,
    trailing_star: bool,
}

struct Chunk {
    preceded_by_star: bool,
    tokens: Vec<Token>,
    cost: usize,
}

enum Token {
    Literal(char),
    AnyRune,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl ComponentGlob {
    pub(super) fn parse(source: &str) -> Option<Self> {
        let mut chars = source.chars().peekable();
        let mut chunks = Vec::new();
        let mut trailing_star = false;
        while chars.peek().is_some() {
            let preceded_by_star = chars.next_if_eq(&'*').is_some();
            if preceded_by_star {
                while chars.next_if_eq(&'*').is_some() {}
                if chars.peek().is_none() {
                    trailing_star = true;
                    break;
                }
            }
            let mut tokens = Vec::new();
            let mut cost = 1;
            while let Some(ch) = chars.next_if(|ch| *ch != '*') {
                let token = match ch {
                    '?' => Token::AnyRune,
                    '\\' => Token::Literal(chars.next()?),
                    '[' => parse_class(&mut chars)?,
                    ch => Token::Literal(ch),
                };
                cost += match &token {
                    Token::Class { ranges, .. } => ranges.len() + 1,
                    _ => 1,
                };
                tokens.push(token);
            }
            chunks.push(Chunk {
                preceded_by_star,
                tokens,
                cost,
            });
        }
        Some(Self {
            chunks,
            trailing_star,
        })
    }

    /// Match one slash-free component using Go's bytewise star search and rune-based classes.
    pub(super) fn matches(&self, mut name: &[u8], budget: &mut PlanBudget) -> Option<bool> {
        for (index, chunk) in self.chunks.iter().enumerate() {
            let must_end = index + 1 == self.chunks.len() && !self.trailing_star;
            let last_offset = if chunk.preceded_by_star {
                name.len()
            } else {
                0
            };
            let mut matched = None;
            for offset in 0..=last_offset {
                budget.record_filter_work(chunk.cost)?;
                if let Some(rest) = chunk.strip_prefix(&name[offset..])
                    && (!must_end || rest.is_empty())
                {
                    matched = Some(rest);
                    break;
                }
            }
            let Some(rest) = matched else {
                return Some(false);
            };
            name = rest;
        }
        Some(self.trailing_star || name.is_empty())
    }
}

impl Chunk {
    fn strip_prefix<'a>(&self, mut name: &'a [u8]) -> Option<&'a [u8]> {
        for token in &self.tokens {
            name = match token {
                Token::Literal(literal) => {
                    let mut utf8 = [0; 4];
                    name.strip_prefix(literal.encode_utf8(&mut utf8).as_bytes())?
                }
                Token::AnyRune => split_rune(name)?.1,
                Token::Class { negated, ranges } => {
                    let (rune, rest) = split_rune(name)?;
                    let contained = ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&rune));
                    if contained == *negated {
                        return None;
                    }
                    rest
                }
            };
        }
        Some(name)
    }
}

fn parse_class(chars: &mut Peekable<Chars<'_>>) -> Option<Token> {
    let negated = chars.next_if_eq(&'^').is_some();
    let mut ranges = Vec::new();
    loop {
        let lo = class_char(chars)?;
        let hi = if chars.next_if_eq(&'-').is_some() {
            class_char(chars)?
        } else {
            lo
        };
        ranges.push((lo, hi));
        if chars.next_if_eq(&']').is_some() {
            return Some(Token::Class { negated, ranges });
        }
    }
}

fn class_char(chars: &mut Peekable<Chars<'_>>) -> Option<char> {
    match chars.next()? {
        '\\' => chars.next(),
        '-' | ']' => None,
        ch => Some(ch),
    }
}

fn split_rune(bytes: &[u8]) -> Option<(char, &[u8])> {
    let (&first, rest) = bytes.split_first()?;
    let width = match first {
        0..=0x7f => return Some((char::from(first), rest)),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Some((char::REPLACEMENT_CHARACTER, rest)),
    };
    if let Some(text) = bytes
        .get(..width)
        .and_then(|prefix| std::str::from_utf8(prefix).ok())
    {
        return Some((text.chars().next()?, &bytes[width..]));
    }
    Some((char::REPLACEMENT_CHARACTER, rest))
}
