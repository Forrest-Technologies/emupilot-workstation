//! Structures in the memory of a guest: written down by somebody as in C, or as Linux describes its own (BTF).

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};

use super::names::text_at;

pub type Id = usize;

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// Nothing that can be shown, such as a function.
    Unknown,
    Number {
        bytes: u32,
        signed: bool,
    },
    /// One or more of these are text.
    Letter,
    Truth {
        bytes: u32,
    },
    Pointer {
        to: Option<Id>,
        bytes: u32,
    },
    Array {
        of: Id,
        count: u32,
    },
    Struct {
        bytes: u32,
        members: Vec<Member>,
    },
    Choice {
        bytes: u32,
        values: Arc<Vec<(u64, String)>>,
    },
    /// Another name for something else.
    Alias(Id),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// Empty for a structure whose members count as those of the one around it.
    pub name: String,
    pub shape: Id,
    /// Where it begins, in bits.
    pub at: u32,
    /// For fields smaller than their type.
    pub bits: Option<u32>,
    pub about: String,
}

/// Structures that were taught together.
#[derive(Debug, Default)]
pub struct Library {
    pub source: String,
    shapes: Vec<Shape>,
    names: HashMap<String, Id>,
    /// The other way around, for structures.
    called: HashMap<Id, String>,
}

impl Library {
    pub fn find(&self, name: &str) -> Option<Id> {
        let name = ["struct ", "union ", "enum "].iter().find_map(|p| name.strip_prefix(p)).unwrap_or(name);
        self.names.get(name.trim()).copied()
    }

    /// Follows other names to what they stand for.
    pub fn shape(&self, id: Id) -> &Shape {
        let mut id = id;
        for _ in 0..64 {
            match self.shapes.get(id) {
                Some(Shape::Alias(to)) => id = *to,
                Some(shape) => return shape,
                None => break,
            }
        }
        &Shape::Unknown
    }

    pub fn bytes(&self, id: Id) -> u64 {
        match self.shape(id) {
            Shape::Unknown | Shape::Alias(_) => 0,
            Shape::Letter => 1,
            Shape::Number { bytes, .. }
            | Shape::Truth { bytes }
            | Shape::Pointer { bytes, .. }
            | Shape::Struct { bytes, .. }
            | Shape::Choice { bytes, .. } => *bytes as u64,
            Shape::Array { of, count } => self.bytes(*of).saturating_mul(*count as u64),
        }
    }

    /// The name of a structure, also when it is known by another one.
    pub fn name(&self, id: Id) -> Option<&str> {
        let mut id = id;
        for _ in 0..64 {
            if let Some(name) = self.called.get(&id) {
                return Some(name);
            }
            let Some(Shape::Alias(to)) = self.shapes.get(id) else { break };
            id = *to;
        }
        None
    }

    /// Whether both are the same structure.
    #[cfg(test)]
    fn same(&self, a: Id, b: Id) -> bool {
        std::ptr::eq(self.shape(a), self.shape(b))
    }

    /// The members with those of nameless structures in between, and where they are in bits.
    pub fn members(&self, id: Id) -> Vec<(u32, &Member)> {
        let mut all = Vec::new();
        self.collect(id, 0, 0, &mut all);
        all
    }

    fn collect<'a>(&'a self, id: Id, base: u32, depth: u32, all: &mut Vec<(u32, &'a Member)>) {
        let Shape::Struct { members, .. } = self.shape(id) else { return };
        for member in members {
            let at = base.saturating_add(member.at);
            if member.name.is_empty() && depth < 16 && matches!(self.shape(member.shape), Shape::Struct { .. }) {
                self.collect(member.shape, at, depth + 1, all);
            } else if !member.name.is_empty() {
                all.push((at, member));
            }
        }
    }

    /// Names of structures that contain `part`, with their size.
    pub fn matching(&self, part: &str) -> Vec<(&str, u64)> {
        let part = part.to_lowercase();
        let mut found: Vec<_> = self
            .names
            .iter()
            .filter(|(name, id)| {
                name.to_lowercase().contains(&part) && matches!(self.shape(**id), Shape::Struct { .. })
            })
            .map(|(name, id)| (name.as_str(), self.bytes(*id)))
            .collect();
        found.sort();
        found
    }

    /// What a member is, as it would be written in C.
    pub fn describe(&self, id: Id) -> String {
        match self.shape(id) {
            Shape::Unknown => "unknown".into(),
            Shape::Letter => "char".into(),
            Shape::Truth { .. } => "bool".into(),
            Shape::Number { bytes, signed } => format!("{}{}", if *signed { "i" } else { "u" }, bytes * 8),
            Shape::Pointer { to, .. } => {
                let to = to.map(|t| self.name(t).map_or_else(|| self.describe_plainly(t), str::to_owned));
                format!("pointer to {}", to.unwrap_or_else(|| "anything".into()))
            }
            Shape::Array { of, count } => format!("{}[{count}]", self.describe(*of)),
            Shape::Struct { .. } => self.name(id).unwrap_or("structure").to_owned(),
            Shape::Choice { .. } => self.name(id).unwrap_or("enum").to_owned(),
            Shape::Alias(_) => unreachable!("names were followed"),
        }
    }

    /// Without going on to what a pointer to a pointer leads to, which could be itself.
    fn describe_plainly(&self, id: Id) -> String {
        match self.shape(id) {
            Shape::Pointer { .. } => "a pointer".into(),
            Shape::Array { .. } => "an array".into(),
            Shape::Struct { .. } => "a structure".into(),
            Shape::Unknown => "something unknown".into(),
            _ => self.describe(id),
        }
    }

    fn add(&mut self, shape: Shape) -> Id {
        self.shapes.push(shape);
        self.shapes.len() - 1
    }

    fn call(&mut self, name: &str, id: Id) {
        self.names.insert(name.to_owned(), id);
        self.called.entry(id).or_insert_with(|| name.to_owned());
    }

    // ---- Written down ----------------------------------------------------------------------------------

    /// Reads declarations as in C: `struct task { u32 pid; char name[16]; struct task *next; };`. A comment behind
    /// a member explains it. `pointer` is how many bytes the guest's pointers have.
    pub fn parse(source: &str, text: &str, pointer: u32) -> Result<Self> {
        let mut parser = Parser {
            library: Library { source: source.to_owned(), ..Self::default() },
            words: words(text)?,
            at: 0,
            pointer,
            unfinished: HashMap::new(),
        };
        parser.everything()?;
        let library = parser.library;
        let missing = |id: &Id| matches!(library.shapes[*id], Shape::Unknown);
        // Pointers to what was not described are fine, but the size of anything else would be wrong.
        for (name, id) in &library.names {
            let Shape::Struct { members, .. } = &library.shapes[*id] else { continue };
            for member in members {
                let mut inner = member.shape;
                while let Shape::Array { of, .. } | Shape::Alias(of) = &library.shapes[inner] {
                    inner = *of;
                }
                ensure!(
                    !missing(&inner),
                    "The member '{}' of '{name}' is a structure that is not described above it.",
                    member.name
                );
            }
        }
        ensure!(!library.matching("").is_empty(), "No structure is described there.");
        Ok(library)
    }

    // ---- From Linux ------------------------------------------------------------------------------------

    /// Reads the BPF type format, in which Linux and tools for it describe all types they use.
    pub fn of_btf(source: &str, bytes: &[u8]) -> Result<Self> {
        let number = |at: usize| -> Result<u32> {
            let part = bytes.get(at..at + 4).context("The type information ends too early.")?;
            Ok(u32::from_le_bytes(part.try_into().unwrap()))
        };
        ensure!(number(0)? & 0xFF_FFFF == 0x01_EB9F, "This is not type information of Linux (BTF).");
        // Later versions of Linux have more in the header, and describe the sizes of the kinds of types there are.
        let head = number(4)? as usize;
        ensure!((24..=4096).contains(&head), "The header of the type information is damaged.");
        let part =
            |at: usize| -> Result<(usize, usize)> { Ok((head + number(at)? as usize, number(at + 4)? as usize)) };
        let (types, type_bytes) = part(8)?;
        let (texts, text_bytes) = part(16)?;
        let sizes = if head >= 32 { part(24)? } else { (0, 0) };
        let sizes = bytes.get(sizes.0..sizes.0 + sizes.1).unwrap_or_default();
        let texts = bytes.get(texts..texts + text_bytes).context("The type information ends too early.")?;
        let mut library = Self { source: source.to_owned(), shapes: vec![Shape::Unknown], ..Self::default() };
        let (mut at, end) = (types, types + type_bytes);
        while at < end {
            let (name, info, size) = (number(at)?, number(at + 4)?, number(at + 8)?);
            at += 12;
            let count = (info & 0xFF_FFFF) as usize;
            let (kind, has_flag) = (info >> 24 & 127, info >> 31 == 1);
            let name = text_at(texts, name as usize);
            let mut is_named = false;
            let shape = match kind {
                1 => {
                    let about = number(at)?;
                    at += 4;
                    let (encoding, bytes) = (about >> 24 & 15, size);
                    match encoding {
                        _ if name == "char" => Shape::Letter,
                        4 => Shape::Truth { bytes },
                        _ => Shape::Number { bytes, signed: encoding & 1 == 1 },
                    }
                }
                2 => Shape::Pointer { to: (size != 0).then_some(size as Id), bytes: 8 },
                3 => {
                    let (of, count) = (number(at)? as Id, number(at + 8)?);
                    at += 12;
                    Shape::Array { of, count }
                }
                4 | 5 => {
                    let mut members = Vec::new();
                    for _ in 0..count {
                        let (name, shape, place) = (number(at)?, number(at + 4)? as Id, number(at + 8)?);
                        at += 12;
                        let (place, bits) = match has_flag {
                            true => (place & 0xFF_FFFF, Some(place >> 24).filter(|b| *b > 0)),
                            false => (place, None),
                        };
                        let name = text_at(texts, name as usize);
                        members.push(Member { name, shape, at: place, bits, about: String::new() });
                    }
                    is_named = true;
                    Shape::Struct { bytes: size, members }
                }
                6 | 19 => {
                    let mut values = Vec::new();
                    for _ in 0..count {
                        let (name, low) = (number(at)?, number(at + 4)? as u64);
                        let high = if kind == 19 { (number(at + 8)? as u64) << 32 } else { 0 };
                        at += if kind == 19 { 12 } else { 8 };
                        values.push((high | low, text_at(texts, name as usize)));
                    }
                    is_named = true;
                    Shape::Choice { bytes: size, values: Arc::new(values) }
                }
                // Names, and words such as const that change nothing.
                8 => {
                    is_named = true;
                    Shape::Alias(size as Id)
                }
                9..=11 | 18 => Shape::Alias(size as Id),
                13 => {
                    at += count * 8;
                    Shape::Unknown
                }
                14 | 17 => {
                    at += 4;
                    if kind == 17 { Shape::Unknown } else { Shape::Alias(size as Id) }
                }
                15 => {
                    at += count * 12;
                    Shape::Unknown
                }
                16 => Shape::Number { bytes: size, signed: true },
                7 | 12 => Shape::Unknown,
                _ => {
                    let size = sizes.get(kind as usize * 4..kind as usize * 4 + 2).with_context(|| {
                        format!("The type information has parts that are not known here (kind {kind}).")
                    })?;
                    at += size[0] as usize + count * size[1] as usize;
                    Shape::Unknown
                }
            };
            let id = library.add(shape);
            if is_named && !name.is_empty() {
                // A structure and another name for it can share that name. The structure is what counts.
                if kind != 8 || !library.names.contains_key(&name) {
                    library.names.insert(name.clone(), id);
                }
                library.called.insert(id, name);
            }
        }
        let is_known = |id: &Id| *id < library.shapes.len();
        ensure!(
            library.shapes.iter().all(|shape| match shape {
                Shape::Pointer { to, .. } => to.iter().all(is_known),
                Shape::Array { of, .. } | Shape::Alias(of) => is_known(of),
                Shape::Struct { members, .. } => members.iter().all(|m| is_known(&m.shape)),
                _ => true,
            }),
            "This describes types with the help of others that are not in it, as modules of Linux do. Use the \
             description of Linux itself."
        );
        Ok(library)
    }
}

// ---- Reading declarations ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Word {
    Name(String),
    Number(u64),
    Sign(char),
    /// A comment, which explains what comes before it on the same line.
    Note(String),
}

/// Splits a text into words. The number is the line, to say where something is wrong.
fn words(text: &str) -> Result<Vec<(usize, Word)>> {
    let mut found = Vec::new();
    let mut constants: HashMap<String, u64> = HashMap::new();
    let mut rest = text;
    let mut line = 1;
    while let Some(c) = rest.chars().next() {
        let split = |n: usize| rest.split_at(n);
        let while_ = |is: fn(char) -> bool| rest.find(|c| !is(c)).unwrap_or(rest.len());
        let end_of_line = rest.find('\n').unwrap_or(rest.len());
        let (word, later) = match c {
            '\n' => {
                line += 1;
                (None, &rest[1..])
            }
            _ if c.is_whitespace() => (None, &rest[c.len_utf8()..]),
            '#' => {
                // Numbers with a name are often the lengths of arrays.
                let mut parts = rest[1..end_of_line].split_whitespace();
                if parts.next() == Some("define")
                    && let (Some(name), Some(value)) = (parts.next(), parts.next())
                    && let Some(value) = literal(value)
                {
                    constants.insert(name.to_owned(), value);
                }
                (None, &rest[end_of_line..])
            }
            '/' if rest.starts_with("//") => {
                (Some(Word::Note(rest[2..end_of_line].trim_start_matches('/').trim().to_owned())), &rest[end_of_line..])
            }
            '/' if rest.starts_with("/*") => {
                let end = rest.find("*/").with_context(|| format!("The comment in line {line} has no end."))?;
                let lines = rest[2..end].lines().map(|l| l.trim().trim_start_matches('*').trim());
                let note = lines.filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
                let first = line;
                line += rest[..end].matches('\n').count();
                found.push((first, Word::Note(note)));
                (None, &rest[end + 2..])
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                let (name, later) = split(while_(|c| c.is_ascii_alphanumeric() || c == '_'));
                let word = constants.get(name).map_or_else(|| Word::Name(name.to_owned()), |v| Word::Number(*v));
                (Some(word), later)
            }
            _ if c.is_ascii_digit() => {
                let (digits, later) = split(while_(|c| c.is_ascii_alphanumeric()));
                let value = literal(digits).with_context(|| format!("'{digits}' in line {line} is not a number."))?;
                (Some(Word::Number(value)), later)
            }
            _ if "{}[]();:,*=-".contains(c) => (Some(Word::Sign(c)), &rest[1..]),
            _ => bail!("'{c}' in line {line} is not understood. Describe structures as in C."),
        };
        found.extend(word.map(|w| (line, w)));
        rest = later;
    }
    Ok(found)
}

fn literal(text: &str) -> Option<u64> {
    let text = text.trim_matches(|c| matches!(c, '(' | ')')).trim_end_matches(['u', 'U', 'l', 'L']);
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}

struct Parser {
    library: Library,
    words: Vec<(usize, Word)>,
    at: usize,
    pointer: u32,
    /// Structures that were mentioned, and not described yet.
    unfinished: HashMap<String, Id>,
}

/// A structure while its members are laid out.
struct Layout {
    is_union: bool,
    is_packed: bool,
    /// Bits used so far.
    used: u32,
    align: u32,
    members: Vec<Member>,
}

impl Parser {
    fn line(&self) -> usize {
        self.words.get(self.at.min(self.words.len().saturating_sub(1))).map_or(1, |w| w.0)
    }

    /// The next word that is not a comment.
    fn peek(&mut self) -> Option<&Word> {
        while matches!(self.words.get(self.at), Some((_, Word::Note(_)))) {
            self.at += 1;
        }
        self.words.get(self.at).map(|w| &w.1)
    }

    fn next(&mut self) -> Result<Word> {
        let word = self.peek().cloned().context("The description ends in the middle of something.")?;
        self.at += 1;
        Ok(word)
    }

    fn takes(&mut self, sign: char) -> bool {
        let found = self.peek() == Some(&Word::Sign(sign));
        self.at += found as usize;
        found
    }

    fn takes_name(&mut self, name: &str) -> bool {
        let found = matches!(self.peek(), Some(Word::Name(n)) if n == name);
        self.at += found as usize;
        found
    }

    fn need(&mut self, sign: char) -> Result<()> {
        let line = self.line();
        ensure!(self.takes(sign), "'{sign}' is missing in line {line}.");
        Ok(())
    }

    fn name(&mut self) -> Result<String> {
        let line = self.line();
        match self.next()? {
            Word::Name(name) => Ok(name),
            other => bail!("A name is missing in line {line}, there is {other:?}."),
        }
    }

    fn number(&mut self) -> Result<u64> {
        let line = self.line();
        let minus = self.takes('-');
        match self.next()? {
            Word::Number(value) => Ok(if minus { value.wrapping_neg() } else { value }),
            other => bail!("A number is missing in line {line}, there is {other:?}."),
        }
    }

    fn everything(&mut self) -> Result<()> {
        while self.peek().is_some() {
            if self.takes(';') {
                continue;
            }
            let is_name = self.takes_name("typedef");
            let base = self.base()?;
            while !self.takes(';') {
                let (name, shape) = self.declarator(base)?;
                if is_name {
                    let alias = self.library.add(Shape::Alias(shape));
                    // A structure without a name of its own gets this one.
                    if self.library.name(shape).is_none() {
                        self.library.called.insert(shape, name.clone());
                    }
                    self.library.names.entry(name.clone()).or_insert(alias);
                }
                self.takes(',');
            }
        }
        Ok(())
    }

    /// `__attribute__((packed))` and `__packed`. Others do not change where members are, or are too rare to matter.
    fn attributes(&mut self) -> Result<bool> {
        let mut is_packed = false;
        loop {
            if self.takes_name("packed") || self.takes_name("__packed") {
                is_packed = true;
            } else if self.takes_name("__attribute__") {
                self.need('(')?;
                let mut depth = 1;
                while depth > 0 {
                    match self.next()? {
                        Word::Sign('(') => depth += 1,
                        Word::Sign(')') => depth -= 1,
                        Word::Name(name) if name.trim_matches('_') == "packed" => is_packed = true,
                        Word::Name(name) if name.trim_matches('_') == "aligned" => {
                            bail!("Alignment given by hand is not supported (line {}). Add padding.", self.line())
                        }
                        _ => {}
                    }
                }
            } else {
                return Ok(is_packed);
            }
        }
    }

    /// The type at the beginning of a declaration, without what belongs to a single name.
    fn base(&mut self) -> Result<Id> {
        while ["const", "volatile", "static", "extern", "inline"].iter().any(|w| self.takes_name(w)) {}
        let packed = self.attributes()?;
        let line = self.line();
        let word = self.name()?;
        let id = match word.as_str() {
            "struct" | "union" => self.structure(word == "union", packed)?,
            "enum" => self.choice()?,
            _ => self.plain(word, line)?,
        };
        while self.takes_name("const") || self.takes_name("volatile") {}
        Ok(id)
    }

    fn plain(&mut self, first: String, line: usize) -> Result<Id> {
        let mut words = vec![first];
        while let Some(Word::Name(next)) = self.peek() {
            let part = matches!(next.as_str(), "int" | "char" | "short" | "long" | "unsigned" | "signed" | "double");
            if !part || !matches!(words.last().unwrap().as_str(), "short" | "long" | "unsigned" | "signed" | "int") {
                break;
            }
            words.push(next.clone());
            self.at += 1;
        }
        let number = |bytes, signed| Shape::Number { bytes, signed };
        let is_unsigned = words.iter().any(|w| w == "unsigned");
        let has = |word: &str| words.iter().filter(|w| *w == word).count();
        let shape = match words[0].as_str() {
            _ if has("char") == 1 && words.len() > 1 => number(1, !is_unsigned),
            "char" => Shape::Letter,
            "bool" | "_Bool" => Shape::Truth { bytes: 1 },
            "void" => Shape::Unknown,
            "u8" | "uint8_t" | "__u8" | "byte" | "uchar" => number(1, false),
            "u16" | "uint16_t" | "__u16" | "__le16" | "ushort" => number(2, false),
            "u32" | "uint32_t" | "__u32" | "__le32" | "uint" => number(4, false),
            "u64" | "uint64_t" | "__u64" | "__le64" => number(8, false),
            "i8" | "int8_t" | "s8" | "__s8" => number(1, true),
            "i16" | "int16_t" | "s16" | "__s16" => number(2, true),
            "i32" | "int32_t" | "s32" | "__s32" => number(4, true),
            "i64" | "int64_t" | "s64" | "__s64" => number(8, true),
            "size_t" | "uintptr_t" | "usize" | "ulong" => number(self.pointer, false),
            "ssize_t" | "intptr_t" | "ptrdiff_t" | "isize" => number(self.pointer, true),
            _ if has("short") > 0 => number(2, !is_unsigned),
            _ if has("long") > 1 => number(8, !is_unsigned),
            _ if has("long") == 1 => number(self.pointer, !is_unsigned),
            "int" | "unsigned" | "signed" => number(4, !is_unsigned),
            name => match self.library.find(name) {
                Some(id) => return Ok(id),
                None => bail!("The type '{name}' in line {line} is not known. Describe it above."),
            },
        };
        Ok(self.library.add(shape))
    }

    /// The place of a structure by that name, which may be described later.
    fn mention(&mut self, name: &str) -> Id {
        if let Some(id) = self.library.names.get(name).or_else(|| self.unfinished.get(name)) {
            return *id;
        }
        let id = self.library.add(Shape::Unknown);
        self.library.called.insert(id, name.to_owned());
        self.unfinished.insert(name.to_owned(), id);
        id
    }

    fn structure(&mut self, is_union: bool, packed: bool) -> Result<Id> {
        let packed = self.attributes()? || packed;
        let name = match self.peek() {
            Some(Word::Name(_)) => Some(self.name()?),
            _ => None,
        };
        if !self.takes('{') {
            let name = name.with_context(|| format!("A name or '{{' is missing in line {}.", self.line()))?;
            return Ok(self.mention(&name));
        }
        let id = match &name {
            Some(name) => {
                ensure!(!self.library.names.contains_key(name), "'{name}' is described twice.");
                self.mention(name)
            }
            None => self.library.add(Shape::Unknown),
        };
        // Whether it is packed can also be said at the end, so look there first.
        let packed = packed || self.is_packed_behind();
        let mut layout = Layout { is_union, is_packed: packed, used: 0, align: 1, members: Vec::new() };
        while !self.takes('}') {
            self.members(&mut layout)?;
        }
        self.attributes()?;
        let bytes = layout.used.div_ceil(8).next_multiple_of(layout.align);
        self.library.shapes[id] = Shape::Struct { bytes, members: layout.members };
        if let Some(name) = name {
            self.unfinished.remove(&name);
            self.library.call(&name, id);
        }
        Ok(id)
    }

    fn is_packed_behind(&mut self) -> bool {
        let start = self.at;
        let mut depth = 1;
        while depth > 0 {
            match self.next() {
                Ok(Word::Sign('{')) => depth += 1,
                Ok(Word::Sign('}')) => depth -= 1,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let packed = self.attributes().unwrap_or(false);
        self.at = start;
        packed
    }

    fn align(&self, id: Id) -> u32 {
        match self.library.shape(id) {
            Shape::Array { of, .. } => self.align(*of),
            // The largest of its members. Packed ones are stored with members at places that say so.
            Shape::Struct { bytes, members } => {
                let most = members.iter().map(|m| self.align(m.shape)).max().unwrap_or(1);
                let fits = members.iter().all(|m| m.bits.is_some() || m.at.is_multiple_of(self.align(m.shape) * 8));
                if fits && bytes.is_multiple_of(most) { most } else { 1 }
            }
            _ => (self.library.bytes(id) as u32).clamp(1, 8),
        }
    }

    /// One line of a structure.
    fn members(&mut self, layout: &mut Layout) -> Result<()> {
        let base = self.base()?;
        let first = layout.members.len();
        loop {
            let line = self.line();
            // Nameless structures, and nameless fields that only leave room.
            let is_nameless = matches!(self.peek(), Some(Word::Sign(';' | ':')));
            let (name, shape) = if is_nameless { (String::new(), base) } else { self.declarator(base)? };
            let bits = match self.takes(':') {
                true => Some(self.number()? as u32),
                false => None,
            };
            let bytes = u32::try_from(self.library.bytes(shape)).ok().filter(|b| *b < 1 << 28);
            let bytes = bytes.with_context(|| format!("The member '{name}' in line {line} is too large."))?;
            let align = if layout.is_packed { 1 } else { self.align(shape) };
            let start = if layout.is_union { 0 } else { layout.used };
            let (at, length) = match bits {
                Some(bits) => {
                    ensure!(bits <= bytes * 8, "'{name}' in line {line} has more bits than its type.");
                    let unit = bytes * 8;
                    // A field does not cross into the next unit of its type, and one without bits closes a unit.
                    let crosses = !layout.is_packed && start / unit != (start + bits.max(1) - 1) / unit;
                    (if crosses || bits == 0 { start.next_multiple_of(unit) } else { start }, bits)
                }
                None => (start.next_multiple_of(align * 8), bytes * 8),
            };
            layout.used = layout.used.max(at.checked_add(length).context("The structure is too large.")?);
            layout.align = layout.align.max(align);
            if !name.is_empty() || (bits.is_none() && matches!(self.library.shape(shape), Shape::Struct { .. })) {
                ensure!(
                    name.is_empty() || layout.members.iter().all(|m| m.name != name),
                    "There are two members '{name}' (line {line})."
                );
                layout.members.push(Member { name, shape, at, bits, about: String::new() });
            }
            if !self.takes(',') {
                break;
            }
        }
        let end = self.line();
        self.need(';')?;
        // The comment behind it, if it is on the same line.
        if let Some((line, Word::Note(note))) = self.words.get(self.at)
            && *line == end
        {
            layout.members[first..].iter_mut().for_each(|m| m.about = note.clone());
        }
        Ok(())
    }

    /// Stars, the name, and lengths of arrays.
    fn declarator(&mut self, base: Id) -> Result<(String, Id)> {
        let pointer = self.pointer;
        let mut shape = base;
        while self.takes('*') {
            // Nothing is known about what `void *` leads to.
            let known =
                !matches!(self.library.shapes[shape], Shape::Unknown) || self.library.called.contains_key(&shape);
            shape = self.library.add(Shape::Pointer { to: known.then_some(shape), bytes: pointer });
            while ["const", "volatile", "restrict"].iter().any(|w| self.takes_name(w)) {}
        }
        // A pointer to a function: `int (*call)(void *)`.
        if self.takes('(') {
            self.need('*')?;
            let name = self.name()?;
            self.need(')')?;
            self.need('(')?;
            let mut depth = 1;
            while depth > 0 {
                match self.next()? {
                    Word::Sign('(') => depth += 1,
                    Word::Sign(')') => depth -= 1,
                    _ => {}
                }
            }
            return Ok((name, self.library.add(Shape::Pointer { to: None, bytes: pointer })));
        }
        let name = self.name()?;
        let mut counts = Vec::new();
        while self.takes('[') {
            let count = if self.peek() == Some(&Word::Sign(']')) { 0 } else { self.number()? };
            counts.push(u32::try_from(count).context("An array is too long.")?);
            self.need(']')?;
        }
        for count in counts.into_iter().rev() {
            shape = self.library.add(Shape::Array { of: shape, count });
        }
        Ok((name, shape))
    }

    fn choice(&mut self) -> Result<Id> {
        let name = match self.peek() {
            Some(Word::Name(_)) => Some(self.name()?),
            _ => None,
        };
        let mut bytes = 4;
        if self.takes(':') {
            let base = self.base()?;
            bytes = self.library.bytes(base) as u32;
        }
        if !self.takes('{') {
            let name = name.context("An enum needs a name or values.")?;
            return self.library.find(&name).with_context(|| format!("The enum '{name}' is not described above."));
        }
        let (mut values, mut value) = (Vec::new(), 0u64);
        while !self.takes('}') {
            let name = self.name()?;
            if self.takes('=') {
                value = self.number()?;
            }
            values.push((if bytes < 8 { value & ((1 << (bytes * 8)) - 1) } else { value }, name));
            value = value.wrapping_add(1);
            self.takes(',');
        }
        let id = self.library.add(Shape::Choice { bytes, values: Arc::new(values) });
        if let Some(name) = name {
            self.library.call(&name, id);
        }
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(library: &Library, name: &str) -> Vec<(String, u32)> {
        let id = library.find(name).unwrap();
        library.members(id).into_iter().map(|(at, m)| (m.name.clone(), at)).collect()
    }

    fn place(name: &str, at: u32) -> (String, u32) {
        (name.into(), at)
    }

    const TASK: &str = "
        #define NAME_LENGTH 16
        enum state { READY, RUNNING = 4, WAITING };
        struct list { struct list *next, *prev; };
        /* A thread
         * of the kernel. */
        struct task {
            u32 pid;                 // number of the thread
            char name[NAME_LENGTH];
            enum state state;        /* what it is doing */
            struct task *parent;
            struct list siblings;
            unsigned int is_user : 1, priority : 5;
            u32 : 0;
            void (*entry)(void *argument);
            union { u64 ticks; u32 parts[2]; };
            unsigned long stack;
        };";

    #[test]
    fn members_are_where_a_compiler_puts_them() {
        let library = Library::parse("test", TASK, 8).unwrap();
        let expected = [
            place("pid", 0),
            place("name", 32),
            place("state", 160),
            place("parent", 192),
            place("siblings", 256),
            place("is_user", 384),
            place("priority", 385),
            place("entry", 448),
            place("ticks", 512),
            place("parts", 512),
            place("stack", 576),
        ];
        assert_eq!(places(&library, "struct task"), expected);
        let task = library.find("task").unwrap();
        assert_eq!(library.bytes(task), 80);
        let members = library.members(task);
        let member = |name: &str| members.iter().find(|m| m.1.name == name).unwrap().1;
        assert_eq!(
            (member("pid").about.as_str(), member("state").about.as_str()),
            ("number of the thread", "what it is doing")
        );
        assert!(member("name").about.is_empty());
        assert_eq!(library.describe(member("name").shape), "char[16]");
        assert_eq!(library.describe(member("parent").shape), "pointer to task");
        assert_eq!(library.describe(member("entry").shape), "pointer to anything");
        let Shape::Pointer { to: Some(to), .. } = library.shape(member("parent").shape) else { panic!() };
        assert!(library.same(*to, task));
        let Shape::Choice { values, .. } = library.shape(member("state").shape) else { panic!() };
        assert_eq!(values[2], (5, "WAITING".into()));
        assert_eq!(library.matching("TAS"), [("task", 80)]);
        // The same on a 32-bit system.
        let small = Library::parse("test", TASK, 4).unwrap();
        assert_eq!(small.bytes(small.find("list").unwrap()), 8);
    }

    #[test]
    fn packed_structures_have_no_gaps() {
        for text in [
            "struct __attribute__((packed)) gdtr { u16 limit; u64 base; };",
            "struct gdtr { u16 limit; u64 base; } __attribute__((packed));",
            "packed struct gdtr { u16 limit; u64 base; };",
            "typedef struct { u16 limit; u64 base; } __packed gdtr;",
        ] {
            let library = Library::parse("test", text, 8).unwrap();
            assert_eq!(places(&library, "gdtr"), [place("limit", 0), place("base", 16)], "{text}");
            assert_eq!(library.bytes(library.find("gdtr").unwrap()), 10, "{text}");
        }
        let outer = "struct __packed in { u8 a; u32 b; }; struct out { u8 x; struct in y; u16 z; };";
        assert_eq!(
            places(&Library::parse("test", outer, 8).unwrap(), "out"),
            [place("x", 0), place("y", 8), place("z", 48)]
        );
    }

    #[test]
    fn mistakes_are_explained() {
        let wrong = |text: &str| Library::parse("test", text, 8).unwrap_err().to_string();
        assert!(wrong("struct a { u32 x }").contains("';' is missing in line 1"), "{}", wrong("struct a { u32 x }"));
        assert!(wrong("struct a {\n foo x; };").contains("'foo' in line 2 is not known"));
        assert!(wrong("struct a { struct b x; };").contains("not described above"));
        assert!(wrong("struct a { u32 x; u8 x; };").contains("two members"));
        assert!(wrong("struct a { u8 x : 9; };").contains("more bits"));
        assert!(wrong("struct a { u32 x;").contains("ends in the middle"));
        assert!(wrong("struct a { u32 x; }; struct a { u32 y; };").contains("twice"));
        assert!(wrong("").contains("No structure") && wrong("struct a { u32 x @ 3; };").contains("'@'"));
    }

    /// Type information with a structure that has a list, a name, and two fields of bits.
    pub fn btf() -> Vec<u8> {
        let mut texts = vec![0];
        let mut text = |name: &str| {
            let at = texts.len() as u32;
            texts.extend(name.as_bytes());
            texts.push(0);
            at
        };
        let mut types: Vec<u32> = Vec::new();
        let kind = |kind: u32, count: u32| kind << 24 | count;
        types.extend([text("unsigned int"), kind(1, 0), 4, 32]); // 1
        types.extend([text("char"), kind(1, 0), 1, 8 | 1 << 24]); // 2
        types.extend([0, kind(3, 0), 0, 2, 1, 16]); // 3
        types.extend([0, kind(2, 0), 5]); // 4
        types.extend([text("list_head"), kind(4, 2), 16, text("next"), 4, 0, text("prev"), 4, 64]); // 5
        let flagged = 1 << 31;
        types.extend([text("task_struct"), kind(4, 4) | flagged, 48]); // 6
        types.extend([text("tasks"), 5, 0, text("comm"), 3, 128]);
        types.extend([text("on_rq"), 1, 256 | 1 << 24, text("policy"), 1, 257 | 3 << 24]);
        types.extend([text("task_t"), kind(8, 0), 6]); // 7
        types.extend([0, kind(13, 1), 0, 0, 1]); // 8
        types.extend([text("e"), kind(6, 1), 4, text("ONE"), 1]); // 9
        let types: Vec<u8> = types.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut all = vec![0x9F, 0xEB, 1, 0];
        for value in [24, 0, types.len() as u32, types.len() as u32, texts.len() as u32] {
            all.extend(value.to_le_bytes());
        }
        all.extend(types);
        all.extend(texts);
        all
    }

    #[test]
    fn linux_describes_itself() {
        let bytes = btf();
        let library = Library::of_btf("Linux", &bytes).unwrap();
        let task = library.find("task_struct").unwrap();
        assert_eq!((library.bytes(task), library.find("task_t").map(|t| library.same(t, task))), (48, Some(true)));
        assert_eq!(
            places(&library, "task_struct"),
            [place("tasks", 0), place("comm", 128), place("on_rq", 256), place("policy", 257)]
        );
        let members = library.members(task);
        assert_eq!((members[1].1.bits, members[3].1.bits), (None, Some(3)));
        assert_eq!(library.describe(members[1].1.shape), "char[16]");
        assert_eq!(library.matching("").len(), 3);
        for length in [10, 30, bytes.len() - 1] {
            assert!(Library::of_btf("Linux", &bytes[..length]).is_err());
        }
        assert!(Library::of_btf("Linux", b"something else entirely").is_err());
    }

    #[test]
    fn a_newer_linux_can_have_kinds_nobody_knows_here() {
        let old = btf();
        let number = |at: usize| u32::from_le_bytes(old[at..at + 4].try_into().unwrap());
        let (types, texts) = (number(12), number(20));
        // A type of kind 40 with 4 bytes and two parts of 8, before all others would move them. So it comes last.
        let strange: Vec<u8> = [0, 40 << 24 | 2, 0, 7, 7, 7, 7, 7].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
        let mut sizes = [0; 41 * 4];
        sizes[160..162].copy_from_slice(&[4, 8]);
        let types = types + strange.len() as u32;
        let mut new = vec![0x9F, 0xEB, 1, 0];
        for value in [32, 0, types, types + sizes.len() as u32, texts, types, sizes.len() as u32] {
            new.extend(value.to_le_bytes());
        }
        new.extend(&old[24..old.len() - texts as usize]);
        new.extend(&strange);
        new.extend(sizes);
        new.extend(&old[old.len() - texts as usize..]);
        let library = Library::of_btf("Linux", &new).unwrap();
        assert_eq!(places(&library, "task_struct").len(), 4);
        // Without the sizes, nobody can know what comes after it.
        new[28] = 0;
        assert!(Library::of_btf("Linux", &new).unwrap_err().to_string().contains("kind 40"));

        // A module refers to types of the system, which are not in it.
        let mut module = old.clone();
        module[24 + 16 + 16 + 24 + 8] = 200;
        assert!(Library::of_btf("Linux", &module).unwrap_err().to_string().contains("modules"));
    }
}
