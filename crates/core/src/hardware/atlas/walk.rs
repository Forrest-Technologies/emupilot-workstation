//! Structures in memory: their members by name, along pointers and through lists.

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};

use super::super::{Kind, Space};
use super::bits::{Form, Piece};
use super::journal::Home;
use super::places::{Atlas, no_touch};
use super::shapes::{Id, Library, Member, Shape};
use super::{Entry, Field, Part, Place, Site};

/// Steps along a list before it counts as endless.
const MOST_STEPS: usize = 10_000;
/// Elements of an array that are listed.
const MOST_ELEMENTS: u32 = 1024;
/// Members that usually say which one of its kind a structure is.
const TELLING: [&str; 8] = ["comm", "name", "pid", "id", "tgid", "state", "__state", "flags"];

/// Bytes of memory and where they are.
pub struct Window {
    pub bytes: Vec<u8>,
    pub(super) parts: Vec<(u64, usize)>,
}

impl Window {
    /// Physical address of the first byte.
    pub fn place(&self) -> Option<u64> {
        self.parts.first().map(|p| p.0)
    }

    pub(super) fn part(&self, at: usize, length: usize) -> Home {
        let (mut skip, mut left) = (at, length);
        let mut found = Vec::new();
        for (address, size) in &self.parts {
            if skip >= *size {
                skip -= size;
                continue;
            }
            let here = (size - skip).min(left);
            if here > 0 {
                found.push((address + skip as u64, here));
            }
            left -= here;
            skip = 0;
        }
        Home::Memory(found)
    }

    /// A field of `width` bits from bit `from`.
    pub fn field(&self, name: &str, from: u64, width: u32, form: Form) -> Field {
        let (start, shift) = ((from / 8) as usize, (from % 8) as u8);
        let length = (shift as u32 + width).div_ceil(8) as usize;
        let mut pieces = super::bits::whole(width as u8);
        pieces[0] = Piece { from: shift, ..pieces[0] };
        self.show(name, start, length, Part::Bits(pieces, form))
    }

    pub fn show(&self, name: &str, start: usize, length: usize, part: Part) -> Field {
        let mut field = Field { name: name.to_owned(), ..Field::default() };
        match self.bytes.get(start..start + length) {
            Some(bytes) => {
                (field.value, field.meaning) = part.show(bytes);
                field.site = Some(Site { home: self.part(start, length), part, is_mapping: false });
            }
            None => field.value = "not in memory".into(),
        }
        field
    }
}

/// A structure at an address.
#[derive(Clone)]
struct Object {
    library: Arc<Library>,
    shape: Id,
    space: Space,
    address: u64,
    path: String,
}

impl Object {
    fn moved(&self, shape: Id, address: u64, path: String) -> Self {
        Self { shape, address, path, ..self.clone() }
    }

    fn member(&self, name: &str) -> Result<(u64, &Member)> {
        let members = self.library.members(self.shape);
        let found = members.iter().find(|(_, m)| m.name == name);
        let (at, member) = found.with_context(|| {
            format!("{} has no member '{name}'.", self.library.name(self.shape).unwrap_or("The structure"))
        })?;
        Ok((*at as u64, member))
    }
}

impl Atlas<'_> {
    pub fn window(&self, space: Space, address: u64, length: usize) -> Result<Window> {
        let mut window = Window { bytes: Vec::with_capacity(length), parts: Vec::new() };
        let view = self.view()?;
        self.hardware.pieces(view, space, address, length, |region, physical, part| {
            ensure!(region.kind != Kind::Device, no_touch(&region.name, physical));
            window.bytes.resize(part.end, 0);
            view.read_content(region, physical, &mut window.bytes[part.clone()])?;
            window.parts.push((physical, part.len()));
            Ok(())
        })?;
        Ok(window)
    }

    /// Follows `rest`, which begins with the name of a structure, from an address. `None` if the last word is a
    /// field and not a place.
    pub(super) fn structure(&self, space: Space, address: u64, base: &str, rest: &[&str]) -> Result<Option<Place>> {
        let Some((name, rest)) = rest.split_first() else { return Ok(None) };
        // `task_struct[3]` is the fourth one of an array.
        let (plain, index) = match name.split_once('[') {
            Some((plain, index)) => (plain, super::super::parse_address(index.trim_end_matches(']'))?),
            None => (*name, 0),
        };
        let Some((library, shape)) = self.taught.structure(plain) else {
            bail!("No structure '{plain}' is known. Structures have to be taught first.");
        };
        let address = address.wrapping_add(index.wrapping_mul(library.bytes(shape)));
        self.follow(Object { library, shape, space, address, path: format!("{base}/{name}") }, rest)
    }

    fn follow(&self, object: Object, rest: &[&str]) -> Result<Option<Place>> {
        let library = object.library.clone();
        let Some((name, later)) = rest.split_first() else {
            let is_place = match library.shape(object.shape) {
                Shape::Struct { .. } => true,
                Shape::Array { of, .. } => !matches!(library.shape(*of), Shape::Letter),
                _ => false,
            };
            return if is_place { self.show_object(&object).map(Some) } else { Ok(None) };
        };
        match library.shape(object.shape) {
            Shape::Struct { .. } => {
                if let Some(link) = name.strip_prefix("each:") {
                    return self.list(&object, None, Some(link)).map(Some);
                }
                let (at, member) = object.member(name)?;
                if later.first() == Some(&"each") {
                    return self.list(&object, Some((at, member)), None).map(Some);
                }
                let path = format!("{}/{name}", object.path);
                self.follow(object.moved(member.shape, object.address.wrapping_add(at / 8), path), later)
            }
            Shape::Array { of, count } if !matches!(library.shape(*of), Shape::Letter) => {
                let index: u32 =
                    name.parse().ok().with_context(|| format!("'{name}' is not the number of an element."))?;
                ensure!(*count == 0 || index < *count, "The array has the elements 0 to {}.", count - 1);
                let address = object.address.wrapping_add(library.bytes(*of).wrapping_mul(index as u64));
                self.follow(object.moved(*of, address, format!("{}/{index}", object.path)), later)
            }
            Shape::Pointer { to, bytes } => {
                let to = to.filter(|t| library.bytes(*t) > 0);
                let to = to.with_context(|| format!("What {} points to is not described.", object.path))?;
                let address = self.pointer(object.space, object.address, *bytes)?;
                ensure!(address != 0, "{} is empty, it points to nothing.", object.path);
                let mut next = object.moved(to, address, object.path.clone());
                // Pointers are addresses of the guest, no matter how the one that has them was found.
                next.space = self.virtually(object.space);
                // `*` is all of what it points to.
                self.follow(next, if *name == "*" { later } else { rest })
            }
            _ => Ok(None),
        }
    }

    fn virtually(&self, space: Space) -> Space {
        if space == Space::Physical { Space::Virtual { cpu: 0, table: None } } else { space }
    }

    fn pointer(&self, space: Space, address: u64, bytes: u32) -> Result<u64> {
        let window = self.window(space, address, bytes as usize)?;
        Ok(super::wide(&window.bytes) as u64)
    }

    fn show_object(&self, object: &Object) -> Result<Place> {
        let library = &object.library;
        let bytes = library.bytes(object.shape);
        ensure!(bytes <= 1 << 20, "{} is too large to be shown.", object.path);
        let mut place = Place::new(&object.path, library.describe(object.shape), "");
        let cpu = if let Space::Virtual { cpu, .. } = object.space { cpu } else { 0 };
        match library.shape(object.shape) {
            Shape::Struct { .. } => {
                place.about = format!("{bytes} bytes at {:#x}.", object.address);
                let window = self.window(object.space, object.address, bytes as usize)?;
                for (at, member) in library.members(object.shape) {
                    self.show_member(&mut place, library, &window, at as u64, member, cpu);
                }
            }
            Shape::Array { of, count } if !matches!(library.shape(*of), Shape::Letter) => {
                let shown = (*count).min(MOST_ELEMENTS);
                let size = library.bytes(*of);
                let window = self.window(object.space, object.address, (size * shown as u64) as usize)?;
                for index in 0..shown {
                    let member =
                        Member { name: index.to_string(), shape: *of, at: 0, bits: None, about: String::new() };
                    self.show_member(&mut place, library, &window, index as u64 * size * 8, &member, cpu);
                }
                if shown < *count {
                    place.notes.push(format!("Only the first {shown} elements are listed. Name others by number."));
                }
            }
            _ => bail!("{} is a value.", object.path),
        }
        Ok(place)
    }

    fn show_member(&self, place: &mut Place, library: &Library, window: &Window, at: u64, member: &Member, cpu: u32) {
        let name = member.name.as_str();
        let about = |what: String| match member.about.as_str() {
            "" => what,
            about => format!("{what}, {about}"),
        };
        let what = library.describe(member.shape);
        let whole = library.bytes(member.shape) as u32 * 8;
        let width = member.bits.unwrap_or(whole);
        let mut field = match library.shape(member.shape) {
            Shape::Struct { .. } => {
                let start = (at / 8) as usize;
                let inner = window.bytes.get(start..start + (whole / 8) as usize);
                let summary = inner.map_or(String::new(), |bytes| summary(library, member.shape, bytes));
                place.enter(name, about([what, summary].join("  ").trim_end().to_owned()));
                return;
            }
            Shape::Array { of, count } if matches!(library.shape(*of), Shape::Letter) => {
                window.show(name, (at / 8) as usize, *count as usize, Part::Text)
            }
            Shape::Array { of, .. } => {
                let size = library.bytes(*of) as usize;
                let start = (at / 8) as usize;
                let values = match library.shape(*of) {
                    Shape::Number { .. } | Shape::Pointer { .. } if size <= 8 => {
                        let end = (start + (whole / 8) as usize).min(window.bytes.len());
                        let values = window.bytes.get(start..end).unwrap_or_default().chunks_exact(size).take(8);
                        values.map(|v| format!("{:#x}", super::wide(v))).collect::<Vec<_>>().join(", ")
                    }
                    _ => String::new(),
                };
                place.enter(name, about([what, values].join("  ").trim_end().to_owned()));
                return;
            }
            Shape::Number { signed, bytes } if *bytes <= 8 => {
                window.field(name, at, width, if *signed { Form::Signed(width as u8) } else { Form::Number })
            }
            Shape::Letter => window.field(name, at, width, Form::Number),
            Shape::Truth { .. } => window.field(name, at, width, Form::Flag("false", "true")),
            Shape::Choice { values, .. } => window.field(name, at, width, Form::Named(values.clone())),
            Shape::Pointer { .. } => window.field(name, at, width, Form::Address),
            _ => Field { name: name.into(), value: "?".into(), ..Field::default() },
        };
        field.about = about(what);
        let number = field.site.as_ref().and_then(|_| {
            let start = (at / 8) as usize;
            (width == 64).then(|| super::wide(&window.bytes[start..start + 8]) as u64)
        });
        if let Some(symbol) = number.and_then(|n| self.taught.symbol_at(n)) {
            field.meaning = symbol;
        }
        if let (Shape::Pointer { to, .. }, Some(site)) = (library.shape(member.shape), &field.site)
            && let Part::Bits(..) = site.part
        {
            let value = field.value.clone();
            let kind = to.filter(|t| library.bytes(*t) > 0).and_then(|t| library.name(t));
            field.link = match (value.as_str(), kind) {
                ("0x0", _) => {
                    field.meaning = "nothing".into();
                    None
                }
                (_, Some(kind)) => Some(format!("cpu{cpu}/at/{value}/{kind}")),
                _ => Some(format!("cpu{cpu}/at/{value}")),
            };
        }
        place.fields.push(field);
    }

    /// The members of a list: along `next` pointers, or along a list head that is embedded in every one of them.
    /// `link` is `type.member` for a head that is in none of them.
    fn list(&self, start: &Object, member: Option<(u64, &Member)>, link: Option<&str>) -> Result<Place> {
        let library = start.library.clone();
        let (shape, at, is_head) = match (member, link) {
            (Some((at, member)), _) => (start.shape, at, matches!(library.shape(member.shape), Shape::Struct { .. })),
            (_, Some(link)) => {
                let (kind, member) =
                    link.split_once('.').context("Name what is in the list, such as each:module.list.")?;
                let shape = library.find(kind).with_context(|| format!("No structure '{kind}' is known."))?;
                let (at, _) = start.moved(shape, 0, start.path.clone()).member(member)?;
                (shape, at, true)
            }
            _ => unreachable!("a list has a member or a link"),
        };
        let space = self.virtually(start.space);
        let offset = at / 8;
        let name = library.name(shape).context("The structure has no name.")?.to_owned();
        // Where the first pointer is, which is also where a list that goes around ends.
        let first = if link.is_some() { start.address } else { start.address.wrapping_add(offset) };
        let (links, width) = match member.map(|(_, m)| library.shape(m.shape)) {
            Some(Shape::Pointer { bytes, .. }) => (0, *bytes),
            Some(Shape::Struct { .. }) | None => {
                let head = member.map_or(start.shape, |(_, m)| m.shape);
                let all = library.members(head);
                let next = all
                    .iter()
                    .find(|(_, m)| m.name == "next" && matches!(library.shape(m.shape), Shape::Pointer { .. }));
                let (at, next) = next.with_context(|| format!("{} is not a list, it has no `next`.", start.path))?;
                (*at as u64 / 8, library.bytes(next.shape) as u32)
            }
            _ => bail!("{} is not a list. Name a pointer, or a list head.", start.path),
        };
        let cpu = if let Space::Virtual { cpu, .. } = space { cpu } else { 0 };
        let mut place = Place::new(format!("{}/each", start.path), format!("list of {name}"), "");
        if let Some((_, member)) = member {
            place.path = format!("{}/{}/each", start.path, member.name);
        } else if let Some(link) = link {
            place.path = format!("{}/each:{link}", start.path);
        }
        let mut found: Vec<u64> = if link.is_some() { Vec::new() } else { vec![start.address] };
        let mut read = start.space;
        let mut link_at = first.wrapping_add(links);
        for _ in 0..MOST_STEPS {
            let next =
                self.pointer(read, link_at, width).with_context(|| format!("The list breaks off at {link_at:#x}"));
            read = space;
            let next = match next {
                Ok(next) => next,
                Err(e) => {
                    place.notes.push(format!("{e:#}"));
                    break;
                }
            };
            if next == 0 || next == first {
                break;
            }
            let object = if is_head { next.wrapping_sub(offset) } else { next };
            if found.contains(&object) {
                if object != start.address {
                    place.notes.push(format!("After the last one, the list goes back to {object:#x}."));
                }
                break;
            }
            found.push(object);
            link_at = if is_head { next.wrapping_add(links) } else { next.wrapping_add(offset) };
        }
        let bytes = library.bytes(shape) as usize;
        for address in &found {
            let about = match self.window(space, *address, bytes) {
                Ok(window) => summary(&library, shape, &window.bytes),
                Err(e) => format!("{e:#}"),
            };
            let entry =
                Entry { path: format!("cpu{cpu}/at/{address:#x}/{name}"), name: format!("{address:#x}"), about };
            place.inside.push(entry);
        }
        place.about = format!("{} of them.", found.len());
        Ok(place)
    }
}

/// The members that say which one it is.
fn summary(library: &Library, shape: Id, bytes: &[u8]) -> String {
    let members = library.members(shape);
    let say = |(at, member): &(u32, &Member)| {
        let start = *at as usize / 8;
        let width = member.bits.unwrap_or(library.bytes(member.shape) as u32 * 8);
        let raw = bytes.get(start..start + (at % 8 + width).div_ceil(8) as usize)?;
        let number = |form: Form| {
            let pieces = [Piece { from: (at % 8) as u8, width: width as u8, to: 0 }; 4];
            let value = super::bits::extract(&pieces, super::wide(raw));
            let meaning = if matches!(form, Form::Named(_)) { form.meaning(value) } else { String::new() };
            if meaning.is_empty() { form.show(value) } else { meaning }
        };
        let text = match library.shape(member.shape) {
            Shape::Array { of, .. } if matches!(library.shape(*of), Shape::Letter) => Part::Text.show(raw).0,
            Shape::Number { signed: true, bytes: 1..=8 } => number(Form::Signed(width as u8)),
            Shape::Number { bytes: 1..=8, .. } => number(Form::Number),
            Shape::Choice { values, .. } => number(Form::Named(values.clone())),
            _ => return None,
        };
        Some(format!("{} {text}", member.name))
    };
    let telling = TELLING.iter().filter_map(|name| members.iter().find(|(_, m)| m.name == *name));
    let mut said: Vec<_> = telling.filter_map(say).take(4).collect();
    if said.is_empty() {
        said = members.iter().filter_map(say).take(3).collect();
    }
    said.join(", ")
}
