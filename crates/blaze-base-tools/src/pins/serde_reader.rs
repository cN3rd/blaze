//! Borrowed, source-ordered pin rows from serde_json's validated raw values.

use super::{answer_ok, error_at, group_ok, name_ok, release_ok, Answers, Group, PinsError, PinsFile, PinsWhy, Pinned, Platform, Row, Uname, FORM, MOST_PROGRAMS, PENDING};
use alloc::string::ToString;
use alloc::vec::Vec as OwnedVec;
use blaze_own::cap::BTreeSet;
use blaze_own::{Alloc, FixedVec};
use core::fmt;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

struct Pairs<'t>(OwnedVec<(&'t str, &'t RawValue)>);

impl<'de> Deserialize<'de> for Pairs<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;

        impl<'de> Visitor<'de> for Object {
            type Value = Pairs<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = OwnedVec::new();
                while let Some((key, value)) = map.next_entry::<&'de str, &'de RawValue>()? {
                    fields.push((key, value));
                }
                Ok(Pairs(fields))
            }
        }

        deserializer.deserialize_map(Object)
    }
}

fn position(text: &str, part: &str) -> usize {
    part.as_ptr().addr().saturating_sub(text.as_ptr().addr()).min(text.len())
}

fn invalid<'t>(text: &'t str, part: &'t str, found: &'t str, why: PinsWhy) -> PinsError<'t> {
    error_at(text, position(text, part), found, why)
}

fn pairs<'t>(text: &'t str, raw: &'t RawValue, wanted: &'static str) -> Result<Pairs<'t>, PinsError<'t>> {
    serde_json::from_str(raw.get()).map_err(|_| invalid(text, raw.get(), "", PinsWhy::Shape(wanted)))
}

fn schema<'t>(
    text: &'t str,
    raw: &'t RawValue,
    names: &'static [&'static str],
) -> Result<OwnedVec<(&'static str, &'t RawValue)>, PinsError<'t>> {
    let Pairs(entries) = pairs(text, raw, "an object")?;
    let mut found = OwnedVec::new();
    for (key, value) in entries {
        let Some(&name) = names.iter().find(|name| **name == key) else {
            return Err(invalid(text, key, key, PinsWhy::UnknownKey));
        };
        if found.iter().any(|(seen, _)| *seen == name) {
            return Err(invalid(text, key, key, PinsWhy::TwoKeys));
        }
        found.push((name, value));
    }
    for &name in names {
        if !found.iter().any(|(seen, _)| *seen == name) {
            return Err(invalid(text, raw.get(), "", PinsWhy::Missing(name)));
        }
    }
    Ok(found)
}

fn field<'t>(
    text: &'t str,
    raw: &'t RawValue,
    entries: &[(&'static str, &'t RawValue)],
    name: &'static str,
) -> Result<&'t RawValue, PinsError<'t>> {
    entries.iter().find(|(key, _)| *key == name)
        .map(|(_, value)| *value)
        .ok_or_else(|| invalid(text, raw.get(), "", PinsWhy::Missing(name)))
}

fn plain<'t>(text: &'t str, raw: &'t RawValue, wanted: &'static str) -> Result<&'t str, PinsError<'t>> {
    serde_json::from_str::<&'t str>(raw.get())
        .map_err(|_| invalid(text, raw.get(), "", PinsWhy::Shape(wanted)))
}

fn checked_name<'t>(text: &'t str, raw: &'t RawValue, wanted: &'static str) -> Result<&'t str, PinsError<'t>> {
    let name = plain(text, raw, wanted)?;
    if name_ok(name) { Ok(name) } else { Err(invalid(text, raw.get(), name, PinsWhy::BadName)) }
}

fn answer<'t>(text: &'t str, raw: &'t RawValue) -> Result<&'t str, PinsError<'t>> {
    let value = plain(text, raw, "an answer without escapes")?;
    if answer_ok(value) { Ok(value) } else { Err(invalid(text, raw.get(), value, PinsWhy::BadName)) }
}

pub(super) fn read<'t, 'a>(text: &'t str, alloc: Alloc<'a>) -> Result<PinsFile<'t, 'a>, PinsError<'t>> {
    if text.len() > 256 << 20 {
        return Err(error_at(text, 0, "", PinsWhy::Json("pin JSON exceeds 256 MiB".into())));
    }
    let raw: &'t RawValue = serde_json::from_str(text).map_err(|error: serde_json::Error| {
        PinsError { line: error.line(), column: error.column(), found: "", why: PinsWhy::Json(error.to_string()) }
    })?;
    let fields = schema(text, raw, &["comment", "form", "release", "platforms"])?;
    let comment_raw = field(text, raw, &fields, "comment")?;
    let comment = comment_raw.get().strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| invalid(text, comment_raw.get(), "", PinsWhy::Shape("a string")))?;
    let form = field(text, raw, &fields, "form")?;
    if serde_json::from_str::<u64>(form.get()).ok() != Some(FORM) {
        return Err(invalid(text, form.get(), "", PinsWhy::Form));
    }
    let release_raw = field(text, raw, &fields, "release")?;
    let release_text = plain(text, release_raw, "a URL or PENDING")?;
    let release = match release_text {
        PENDING => Pinned::Pending,
        value if release_ok(value) => Pinned::Is(value),
        value => return Err(invalid(text, release_raw.get(), value, PinsWhy::Shape("an https URL or PENDING"))),
    };
    let platforms = field(text, raw, &fields, "platforms")?;
    let Pairs(entries) = pairs(text, platforms, "an object")?;
    let mut rows = FixedVec::new();
    for (triple, raw) in entries {
        let Some(platform) = Platform::from_triple(triple) else {
            return Err(invalid(text, triple, triple, PinsWhy::UnknownPlatform));
        };
        if rows.iter().any(|row: &Row<'t, 'a>| row.platform == platform) {
            return Err(invalid(text, triple, triple, PinsWhy::TwoKeys));
        }
        let row = read_row(text, raw, platform, alloc)?;
        rows.push(row).map_err(|full| invalid(text, raw.get(), full.value.platform.triple(),
            PinsWhy::Shape("at most one row per platform")))?;
    }
    Ok(PinsFile { comment, release, rows })
}

fn read_row<'t, 'a>(text: &'t str, raw: &'t RawValue, platform: Platform, alloc: Alloc<'a>) -> Result<Row<'t, 'a>, PinsError<'t>> {
    let fields = schema(text, raw, &["archive", "digest", "size", "programs", "answers"])?;
    let archive = checked_name(text, field(text, raw, &fields, "archive")?, "the archive's file name")?;
    let digest_raw = field(text, raw, &fields, "digest")?;
    let digest_text = plain(text, digest_raw, "a digest or PENDING")?;
    let digest = match digest_text {
        PENDING => Pinned::Pending,
        hex => {
            let decoded = if hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
                const_hex::decode_to_array::<_, 32>(hex.as_bytes())
            } else {
                Err(const_hex::FromHexError::InvalidStringLength)
            };
            Pinned::Is(decoded.map_err(|why| invalid(text, digest_raw.get(), hex, PinsWhy::Digest(why)))?)
        }
    };
    let size_raw = field(text, raw, &fields, "size")?;
    let size = if plain(text, size_raw, "a size in bytes or PENDING").ok() == Some(PENDING) {
        Pinned::Pending
    } else {
        match serde_json::from_str::<u64>(size_raw.get()) {
            Ok(bytes) if bytes > 0 => Pinned::Is(bytes),
            Ok(_) | Err(_) => return Err(invalid(text, size_raw.get(), "", PinsWhy::Shape("a size in bytes or PENDING"))),
        }
    };
    if matches!(digest, Pinned::Pending) != matches!(size, Pinned::Pending) {
        return Err(invalid(text, digest_raw.get(), "", PinsWhy::HalfPinned));
    }
    let groups = read_groups(text, field(text, raw, &fields, "programs")?, alloc)?;
    let answers = read_answers(text, field(text, raw, &fields, "answers")?)?;
    Ok(Row { platform, archive, digest, size, groups, answers })
}

fn read_groups<'t, 'a>(
    text: &'t str,
    raw: &'t RawValue,
    alloc: Alloc<'a>,
) -> Result<blaze_own::Vec<Group<'t, 'a>, Alloc<'a>>, PinsError<'t>> {
    let Pairs(entries) = pairs(text, raw, "an object")?;
    let mut groups = blaze_own::Vec::new_in(alloc);
    let mut group_names = BTreeSet::<&str>::new();
    let mut program_names = BTreeSet::<&str>::new();
    for (name, raw_list) in entries {
        if !group_ok(name) { return Err(invalid(text, name, name, PinsWhy::BadName)); }
        if !group_names.insert(name) { return Err(invalid(text, name, name, PinsWhy::TwoKeys)); }
        let members: OwnedVec<&'t RawValue> = serde_json::from_str(raw_list.get())
            .map_err(|_| invalid(text, raw_list.get(), "", PinsWhy::Shape("a list of program names")))?;
        let mut programs = blaze_own::Vec::new_in(alloc);
        for member in members {
            let program = checked_name(text, member, "a program name without escapes")?;
            if !program_names.insert(program) { return Err(invalid(text, member.get(), program, PinsWhy::TwoPrograms)); }
            if program_names.len() > MOST_PROGRAMS { return Err(invalid(text, member.get(), program, PinsWhy::TooMany)); }
            programs.push(program);
        }
        groups.push(Group { name, programs });
    }
    Ok(groups)
}

fn read_answers<'t>(text: &'t str, raw: &'t RawValue) -> Result<Answers<'t>, PinsError<'t>> {
    let fields = schema(text, raw, &["hostname", "uname"])?;
    let hostname = answer(text, field(text, raw, &fields, "hostname")?)?;
    let uname_raw = field(text, raw, &fields, "uname")?;
    let uname_fields = schema(text, uname_raw, &["m", "o", "p", "r", "s", "v"])?;
    let flag = |name| -> Result<&'t str, PinsError<'t>> {
        answer(text, field(text, uname_raw, &uname_fields, name)?)
    };
    Ok(Answers { hostname, uname: Uname {
        m: flag("m")?, o: flag("o")?, p: flag("p")?, r: flag("r")?, s: flag("s")?, v: flag("v")?,
    } })
}
