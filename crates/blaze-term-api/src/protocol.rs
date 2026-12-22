//! JSON-RPC, OSC 7770, and canonical snapshot codecs for [`TermRegistry`].

use blaze_own::cap::StringCompat;
use blaze_own::cap::VecCompat;
use blaze_data::{Int, Map, Value};
use blaze_json::{BytesAs, KeyOrder, Limits, Style, WriteOptions, read_in, to_string_in};
use blaze_own::cap::{BTreeMap, BTreeSet, String, Vec};
use blaze_own::{Alloc, DropWith, LinearGuard, replace_linear};

// Only the JSON value boundary takes allocator-parameterized buffers.
use blaze_own::{text::String as JsonText, vec::Vec as JsonList};

use crate::{
    ApiError, EntityId, EntityKind, EntityMeta, MAX_ENTITIES, MAX_MESSAGE_BYTES, MAX_SYMBOLS,
    OscOutcome, PROTOCOL_VERSION, PUA_END, PUA_START, ServerMeta, SymbolRecord, SymbolSource,
    TermRegistry, encode_osc_7770_json, format_hex_color, formatted, is_valid_symbol_name,
    parse_codepoint_str, parse_hex_color, parse_strict_u64,
    registry::{resolve_entity_id, validate_symbol_source},
};

const COMPACT_INSERTION: WriteOptions = WriteOptions {
    style: Style::Compact,
    keys: KeyOrder::Insertion,
    bytes: BytesAs::Refuse,
};

fn json_limits() -> Limits {
    Limits { most_bytes: MAX_MESSAGE_BYTES, ..Limits::SHIPPED }
}

// Map::insert shifts an ordered index. Bound that work on arbitrary JSON
// without restricting the size of already sorted canonical attribute maps.
fn read_message<'a>(raw: &[u8], alloc: Alloc<'a>) -> Result<Value<Alloc<'a>>, ApiError> {
    use blaze_json::{Event, Reader};
    const MAX_UNSORTED_KEYS: usize = 4096;
    let invalid = |e: blaze_json::Error| ApiError::InvalidJson(formatted(format_args!("{e}"), alloc));
    if raw.len() > MAX_UNSORTED_KEYS * 4 {
        let mut reader = Reader::new_in(raw, json_limits(), alloc).map_err(invalid)?;
        let mut maps = LinearGuard::new(Vec::new(), |v| v.drop_with(alloc));
        while let Some(item) = reader.next().map_err(invalid)? {
            match item.event {
                Event::StartMap => maps.try_push((0usize, JsonText::new_in(alloc), true), alloc)
                    .map_err(|e| ApiError::Allocation(e.why))?,
                Event::EndMap => {
                    maps.pop().ok_or_else(|| ApiError::InvalidJson(core::convert::identity::<&str>("unmatched object end").into()))?;
                }
                Event::Key(key) => {
                    let (count, previous, sorted) = maps.last_mut()
                        .ok_or_else(|| ApiError::InvalidJson(core::convert::identity::<&str>("key outside object").into()))?;
                    let current = key.to_string_in(alloc);
                    *count = count.saturating_add(1);
                    *sorted &= previous.as_str() <= current.as_str();
                    if *count > MAX_UNSORTED_KEYS && !*sorted {
                        return Err(ApiError::CapacityExceeded {
                            kind: "unsorted object keys",
                            max: MAX_UNSORTED_KEYS,
                        });
                    }
                    *previous = current;
                }
                Event::StartList | Event::EndList | Event::Null | Event::Bool(_)
                | Event::Int(_) | Event::Float(_) | Event::Text(_) => {}
            }
        }
        if !maps.is_empty() {
            return Err(ApiError::InvalidJson(core::convert::identity::<&str>("unterminated object").into()));
        }
    }
    read_in(raw, json_limits(), alloc).map_err(invalid)
}

fn encode_json<'a>(val: &Value<Alloc<'a>>, alloc: Alloc<'a>) -> String {
    match to_string_in(val, COMPACT_INSERTION, alloc) {
        Ok(s) => core::convert::identity::<&str>(s.as_str()).into(),
        // Do not recurse into the failing encoder to report its own error.
        Err(_) => core::convert::identity::<&str>(r#"{"ok":false,"error":"protocol JSON encoding failed","code":"invalid_json"}"#).into(),
    }
}

fn encode_error(#[blaze::consumes] err: ApiError, alloc: Alloc<'_>) -> String {
    let map = {
        let err = LinearGuard::new(err, |e| e.drop_with(alloc));
        let mut map = Map::with_capacity_in(3, alloc);
        insert_bool(&mut map, "ok", false, alloc);
        let message = LinearGuard::new(formatted(format_args!("{}", &*err), alloc), |s| s.drop_with(alloc));
        insert_str(&mut map, "error", message.as_str(), alloc);
        insert_str(&mut map, "code", err.code(), alloc);
        map
    };
    encode_json(&Value::Map(map), alloc)
}

pub(crate) fn apply_json<'a>(
    reg: &mut TermRegistry<'a>,
    raw: &[u8],
    meta: ServerMeta<'_>,
    alloc: Alloc<'a>,
) -> (String, bool) {
    if raw.len() > MAX_MESSAGE_BYTES {
        let err = ApiError::TooLarge { len: raw.len(), max: MAX_MESSAGE_BYTES };
        return (encode_error(err, alloc), false);
    }
    let val = match read_message(raw, alloc) {
        Ok(v) => v,
        Err(err) => {
            return (encode_error(err, alloc), false);
        }
    };
    let Some(map) = val.as_map() else {
        let err = ApiError::InvalidJson(core::convert::identity::<&str>("top-level value must be an object").into());
        return (encode_error(err, alloc), false);
    };
    apply_map(reg, map, meta, alloc)
}

pub(crate) fn apply_osc_7770<'a>(
    reg: &mut TermRegistry<'a>,
    payload: &[u8],
    meta: ServerMeta<'_>,
    alloc: Alloc<'a>,
) -> OscOutcome {
    if payload.len() > MAX_MESSAGE_BYTES {
        let err = ApiError::TooLarge { len: payload.len(), max: MAX_MESSAGE_BYTES };
        return OscOutcome {
            mutated: false,
            reply_osc: None,
            response_json: encode_error(err, alloc),
        };
    }
    let trimmed = trim_ascii_bytes(payload);
    if trimmed.is_empty() {
        let err = ApiError::InvalidField {
            field: "payload",
            reason: core::convert::identity::<&str>("OSC 7770 payload must not be empty").into(),
        };
        return OscOutcome {
            mutated: false,
            reply_osc: None,
            response_json: encode_error(err, alloc),
        };
    }

    let (map, want_reply) = if trimmed.first() == Some(&b'{') {
        let val = match read_message(trimmed, alloc) {
            Ok(v) => v,
            Err(err) => {
                return OscOutcome {
                    mutated: false,
                    reply_osc: None,
                    response_json: encode_error(err, alloc),
                };
            }
        };
        let Some(map) = val.into_map() else {
            let err =
                ApiError::InvalidJson(core::convert::identity::<&str>("top-level value must be an object").into());
            return OscOutcome {
                mutated: false,
                reply_osc: None,
                response_json: encode_error(err, alloc),
            };
        };
        let want_reply = match opt_bool(&map, "reply", alloc) {
            Ok(b) => b.unwrap_or(false),
            Err(err) => {
                return OscOutcome {
                    mutated: false,
                    reply_osc: None,
                    response_json: encode_error(err, alloc),
                };
            }
        };
        (map, want_reply)
    } else {
        match parse_compact_osc_kv(trimmed, alloc) {
            Ok(parsed) => parsed,
            Err(err) => {
                return OscOutcome {
                    mutated: false,
                    reply_osc: None,
                    response_json: encode_error(err, alloc),
                };
            }
        }
    };

    let (response_json, mutated) = apply_map(reg, &map, meta, alloc);
    let reply_osc = if want_reply {
        match encode_osc_7770_json(response_json.as_str(), alloc) {
            Ok(reply) => Some(reply),
            Err(error) => {
                // The operation already ran. Preserve its mutation flag even if framing failed.
                response_json.free(alloc);
                return OscOutcome {
                    mutated,
                    reply_osc: None,
                    response_json: encode_error(ApiError::Allocation(error), alloc),
                };
            }
        }
    } else {
        None
    };
    OscOutcome { mutated, reply_osc, response_json }
}

fn apply_map<'a>(
    reg: &mut TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    meta: ServerMeta<'_>,
    alloc: Alloc<'a>,
) -> (String, bool) {
    let op = match req_str(map, "op", alloc) {
        Ok(op) => op,
        Err(err) => return (encode_error(err, alloc), false),
    };

    let result: Result<(Value<Alloc<'a>>, bool), ApiError> = match op {
        "ping" => Ok((build_ping_response(reg.revision(), alloc), false)),
        "info" => Ok((build_info_response(reg, meta, alloc), false)),
        "symbol.register" => handle_symbol_register(reg, map, alloc),
        "symbol.unregister" => handle_symbol_unregister(reg, map, alloc),
        "symbol.get" => handle_symbol_get(reg, map, alloc),
        "symbol.list" => Ok((build_symbol_list_response(reg, alloc), false)),
        "entity.bind" => handle_entity_bind(reg, map, alloc),
        "entity.unbind" => handle_entity_unbind(reg, map, alloc),
        "entity.get" => handle_entity_get(reg, map, alloc),
        "entity.list" => handle_entity_list(reg, map, alloc),
        other => Err(ApiError::UnknownOp(core::convert::identity::<&str>(other).into())),
    };

    match result {
        Ok((val, mutated)) => (encode_json(&val, alloc), mutated),
        Err(err) => (encode_error(err, alloc), false),
    }
}

fn build_ping_response<'a>(revision: u64, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut map = Map::with_capacity_in(3, alloc);
    insert_bool(&mut map, "ok", true, alloc);
    insert_u64(&mut map, "protocol", u64::from(PROTOCOL_VERSION), alloc);
    insert_u64(&mut map, "revision", revision, alloc);
    Value::Map(map)
}

fn build_info_response<'a>(
    reg: &TermRegistry<'a>,
    meta: ServerMeta<'_>,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    let mut map = Map::with_capacity_in(8, alloc);
    insert_bool(&mut map, "ok", true, alloc);
    insert_u64(&mut map, "protocol", u64::from(PROTOCOL_VERSION), alloc);
    insert_u64(&mut map, "pid", u64::from(meta.pid), alloc);
    insert_str(&mut map, "socket", meta.socket_path, alloc);
    insert_u64(&mut map, "revision", reg.revision(), alloc);
    insert_u64(&mut map, "symbols", u64::try_from(reg.symbols().len()).unwrap_or(u64::MAX), alloc);
    insert_u64(
        &mut map,
        "entities",
        u64::try_from(reg.entities().len()).unwrap_or(u64::MAX),
        alloc,
    );

    let mut range = JsonList::with_capacity_in(2, alloc);
    range.push(Value::Text(blaze_own::text::format(alloc, format_args!("U+{PUA_START:04X}"))));
    range.push(Value::Text(blaze_own::text::format(alloc, format_args!("U+{PUA_END:04X}"))));
    map.insert(JsonText::from_str_in("pua_range", alloc), Value::List(range));

    Value::Map(map)
}

fn handle_symbol_register<'a>(
    reg: &mut TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let name = req_str(map, "name", alloc)?;
    let requested_cp = opt_codepoint(map, "codepoint", alloc)?;
    let width = match opt_u64(map, "width", alloc)? {
        Some(1) | None => 1u8,
        Some(2) => 2u8,
        Some(other) => {
            return Err(ApiError::InvalidField {
                field: "width",
                reason: formatted(format_args!("expected 1 or 2, got {other}"), alloc),
            });
        }
    };
    let source = parse_symbol_source(map, alloc)?;
    let record = reg.register_symbol(name, requested_cp, width, source, alloc)?;

    let mut out = Map::with_capacity_in(2, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    out.insert(JsonText::from_str_in("symbol", alloc), symbol_to_value(record, alloc));
    Ok((Value::Map(out), true))
}

fn handle_symbol_unregister<'a>(
    reg: &mut TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let name = req_str(map, "name", alloc)?;
    let removed = reg.unregister_symbol(name);
    let mut out = Map::with_capacity_in(2, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    insert_bool(&mut out, "removed", removed, alloc);
    Ok((Value::Map(out), removed))
}

fn handle_symbol_get<'a>(
    reg: &TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let name = opt_str(map, "name", alloc)?;
    let cp = opt_codepoint(map, "codepoint", alloc)?;

    let record = match (name, cp) {
        (Some(n), Some(_) | None) => reg.symbol_by_name(n).ok_or_else(|| ApiError::NotFound {
            kind: "symbol",
            key: core::convert::identity::<&str>(n).into(),
        })?,
        (None, Some(c)) => reg.symbol_by_codepoint(c).ok_or_else(|| ApiError::NotFound {
            kind: "symbol",
            key: formatted(format_args!("U+{c:04X}"), alloc),
        })?,
        (None, None) => {
            return Err(ApiError::InvalidField {
                field: "name",
                reason: core::convert::identity::<&str>("provide `name` or `codepoint`").into(),
            });
        }
    };
    if cp.map_or(false, |requested| requested != record.codepoint) {
        return Err(ApiError::InvalidField {
            field: "codepoint",
            reason: core::convert::identity::<&str>("codepoint does not match the named symbol").into(),
        });
    }

    let mut out = Map::with_capacity_in(2, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    out.insert(JsonText::from_str_in("symbol", alloc), symbol_to_value(record, alloc));
    Ok((Value::Map(out), false))
}

fn build_symbol_list_response<'a>(
    reg: &TermRegistry<'a>,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    let mut out = Map::with_capacity_in(3, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    insert_u64(&mut out, "revision", reg.revision(), alloc);
    out.insert(JsonText::from_str_in("symbols", alloc), sorted_symbols_list(reg.symbols(), alloc));
    Value::Map(out)
}

fn handle_entity_bind<'a>(
    reg: &mut TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let stored = reg.bind_entity(parse_entity(map, 0, alloc)?, alloc)?;

    let mut out = Map::with_capacity_in(2, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    out.insert(JsonText::from_str_in("entity", alloc), entity_to_value(stored, alloc));
    Ok((Value::Map(out), true))
}

fn handle_entity_unbind<'a>(
    reg: &mut TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let removed = {
        let id = LinearGuard::new(parse_entity_id_from_map(map, alloc)?, |id| id.drop_with(alloc));
        reg.unbind_entity(id.kind, id.id.as_str())
    };
    let mut out = Map::with_capacity_in(2, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    insert_bool(&mut out, "removed", removed, alloc);
    Ok((Value::Map(out), removed))
}

fn handle_entity_get<'a>(
    reg: &TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let id = LinearGuard::new(parse_entity_id_from_map(map, alloc)?, |id| id.drop_with(alloc));
    let found = reg.entity(id.kind, id.id.as_str()).ok_or_else(|| ApiError::NotFound {
        kind: "entity",
        key: formatted(format_args!("{}:{}", id.kind.as_str(), id.id.as_str()), alloc),
    })?;
    let mut out = Map::with_capacity_in(2, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    out.insert(JsonText::from_str_in("entity", alloc), entity_to_value(found, alloc));
    Ok((Value::Map(out), false))
}

fn handle_entity_list<'a>(
    reg: &TermRegistry<'a>,
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<(Value<Alloc<'a>>, bool), ApiError> {
    let filter_kind = match opt_str(map, "kind", alloc)? {
        Some(k) => Some(EntityKind::from_str(k).ok_or_else(|| ApiError::InvalidField {
            field: "kind",
            reason: formatted(format_args!("unknown entity kind `{k}`"), alloc),
        })?),
        None => None,
    };

    let mut out = Map::with_capacity_in(3, alloc);
    insert_bool(&mut out, "ok", true, alloc);
    insert_u64(&mut out, "revision", reg.revision(), alloc);
    out.insert(
        JsonText::from_str_in("entities", alloc),
        sorted_entities_list(reg.entities(), filter_kind, alloc),
    );
    Ok((Value::Map(out), false))
}

pub(crate) fn encode_snapshot<'a>(reg: &TermRegistry<'a>, alloc: Alloc<'a>) -> String {
    snapshot_json(reg.revision(), sorted_symbols_list(reg.symbols(), alloc), sorted_entities_list(reg.entities(), None, alloc), alloc)
}

fn snapshot_json<'a>(
    revision: u64,
    symbols: Value<Alloc<'a>>,
    entities: Value<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> String {
    let mut map = Map::with_capacity_in(4, alloc);
    insert_u64(&mut map, "version", u64::from(PROTOCOL_VERSION), alloc);
    insert_u64(&mut map, "revision", revision, alloc);
    map.insert(JsonText::from_str_in("symbols", alloc), symbols);
    map.insert(JsonText::from_str_in("entities", alloc), entities);
    encode_json(&Value::Map(map), alloc)
}

pub(crate) fn snapshot_envelope(revision: u64, alloc: Alloc<'_>) -> usize {
    let empty = snapshot_json(revision, Value::List(JsonList::new_in(alloc)), Value::List(JsonList::new_in(alloc)), alloc);
    let len = empty.len();
    empty.free(alloc);
    len
}

pub(crate) fn symbol_bytes(record: &SymbolRecord, alloc: Alloc<'_>) -> usize {
    let json = encode_json(&symbol_to_value(record, alloc), alloc);
    let len = json.len();
    json.free(alloc);
    len
}

pub(crate) fn entity_bytes(record: &EntityMeta, alloc: Alloc<'_>) -> usize {
    let json = encode_json(&entity_to_value(record, alloc), alloc);
    let len = json.len();
    json.free(alloc);
    len
}

pub(crate) fn decode_snapshot<'a>(
    raw: &[u8],
    alloc: Alloc<'a>,
) -> Result<TermRegistry<'a>, ApiError> {
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::TooLarge { len: raw.len(), max: MAX_MESSAGE_BYTES });
    }
    let val = read_message(raw, alloc)?;
    let Some(root) = val.as_map() else {
        return Err(ApiError::InvalidJson(core::convert::identity::<&str>("snapshot root must be an object").into()));
    };

    let version = req_u64(root, "version", alloc)?;
    if version != u64::from(PROTOCOL_VERSION) {
        return Err(ApiError::InvalidField {
            field: "version",
            reason: formatted(format_args!("unsupported snapshot version {version} (expected {PROTOCOL_VERSION})"), alloc),
        });
    }
    let revision = req_u64(root, "revision", alloc)?;

    let Some(symbols_val) = root.get("symbols").and_then(Value::as_list) else {
        return Err(ApiError::InvalidField {
            field: "symbols",
            reason: core::convert::identity::<&str>("expected array of symbol objects").into(),
        });
    };
    if symbols_val.len() > MAX_SYMBOLS {
        return Err(ApiError::CapacityExceeded { kind: "symbols", max: MAX_SYMBOLS });
    }

    let symbols = <Vec::<SymbolRecord> as blaze_own::cap::TryAlloc>::try_reserved(symbols_val.len()).map_err(blaze_own::AllocFailure::from).map_err(ApiError::Allocation)?;
    let mut symbols = LinearGuard::new(symbols, |v| {
        v.drop_with_alloc_elems(alloc)
    });
    let mut names = LinearGuard::new(BTreeSet::new(), |s| s.drop_with(alloc));
    let mut owners = LinearGuard::new(BTreeMap::new(), |m| m.drop_with(alloc));
    for item in symbols_val.iter() {
        let Some(sym_map) = item.as_map() else {
            return Err(ApiError::InvalidField {
                field: "symbols",
                reason: core::convert::identity::<&str>("every symbol entry must be an object").into(),
            });
        };
        let name = req_str(sym_map, "name", alloc)?;
        if !is_valid_symbol_name(name) {
            return Err(ApiError::InvalidField {
                field: "name",
                reason: core::convert::identity::<&str>("must be 1..=96 bytes matching [a-zA-Z0-9._:-]").into(),
            });
        }
        if !names.try_insert(name, alloc).map_err(|e| ApiError::Allocation(e.why))? {
            return Err(ApiError::InvalidField {
                field: "symbols",
                reason: formatted(format_args!("duplicate symbol name `{name}`"), alloc),
            });
        }
        let codepoint = req_codepoint(sym_map, "codepoint", alloc)?;
        if !(PUA_START..=PUA_END).contains(&codepoint) {
            return Err(ApiError::CodepointOutOfRange { codepoint });
        }
        if let Some(owner) = owners.try_insert(codepoint, name, alloc).map_err(|e| ApiError::Allocation(e.why))? {
            return Err(ApiError::CodepointInUse {
                codepoint,
                owner: blaze_own::cap::try_to_owned(owner).map_err(ApiError::Allocation)?,
            });
        }
        let width_cells = match req_u64(sym_map, "width", alloc)? {
            1 => 1u8,
            2 => 2u8,
            other => {
                return Err(ApiError::InvalidField {
                    field: "width",
                    reason: formatted(format_args!("expected 1 or 2, got {other}"), alloc),
                });
            }
        };
        let source = LinearGuard::new(parse_symbol_source(sym_map, alloc)?, |s| s.drop_with(alloc));
        validate_symbol_source(&source, alloc)?;
        let sym_rev = req_u64(sym_map, "revision", alloc)?;
        symbols.push(SymbolRecord {
            name: blaze_own::cap::try_to_owned(name).map_err(ApiError::Allocation)?,
            codepoint,
            width_cells,
            source: LinearGuard::dismiss(source),
            revision: sym_rev,
        });
    }

    let Some(entities_val) = root.get("entities").and_then(Value::as_list) else {
        return Err(ApiError::InvalidField {
            field: "entities",
            reason: core::convert::identity::<&str>("expected array of entity objects").into(),
        });
    };
    if entities_val.len() > MAX_ENTITIES {
        return Err(ApiError::CapacityExceeded { kind: "entities", max: MAX_ENTITIES });
    }

    let entities = <Vec::<EntityMeta> as blaze_own::cap::TryAlloc>::try_reserved(entities_val.len()).map_err(blaze_own::AllocFailure::from).map_err(ApiError::Allocation)?;
    let mut entities = LinearGuard::new(entities, |v| {
        v.drop_with_alloc_elems(alloc)
    });
    for item in entities_val.iter() {
        let Some(ent_map) = item.as_map() else {
            return Err(ApiError::InvalidField {
                field: "entities",
                reason: core::convert::identity::<&str>("every entity entry must be an object").into(),
            });
        };
        let ent_rev = req_u64(ent_map, "revision", alloc)?;
        entities.push(parse_entity(ent_map, ent_rev, alloc)?);
    }

    // Borrow the complete records only after the last possible vector growth.
    {
        let mut ids = LinearGuard::new(BTreeSet::new(), |s| s.drop_with(alloc));
        for entity in entities.iter() {
            let id = &entity.id;
            if !ids.try_insert((id.kind, id.id.as_str()), alloc).map_err(|e| ApiError::Allocation(e.why))? {
                return Err(ApiError::InvalidField {
                    field: "entities",
                    reason: formatted(format_args!("duplicate entity `{}:{}`", id.kind.as_str(), id.id.as_str()), alloc),
                });
            }
        }
    }

    let mut revisions = LinearGuard::new(BTreeSet::new(), |s| s.drop_with(alloc));
    for rev in symbols.iter().map(|s| s.revision).chain(entities.iter().map(|e| e.revision)) {
        if rev == 0 || rev > revision || !revisions.try_insert(rev, alloc).map_err(|e| ApiError::Allocation(e.why))? {
            return Err(ApiError::InvalidField {
                field: "revision",
                reason: core::convert::identity::<&str>("record revisions must be unique and within 1..=registry revision").into(),
            });
        }
    }

    TermRegistry::from_validated_parts(
        alloc,
        revision,
        LinearGuard::dismiss(symbols),
        LinearGuard::dismiss(entities),
    )
}

fn sorted_symbols_list<'a>(symbols: &[SymbolRecord], alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut sorted = LinearGuard::new(Vec::with_capacity(symbols.len()), |v| v.drop_with(alloc));
    sorted.extend_from_iter(symbols.iter(), alloc);
    sorted.sort_unstable_by(|a, b| a.name.as_str().cmp(b.name.as_str()));

    let mut list = JsonList::with_capacity_in(sorted.len(), alloc);
    for &symbol in sorted.iter() {
        list.push(symbol_to_value(symbol, alloc));
    }
    Value::List(list)
}

fn sorted_entities_list<'a>(
    entities: &[EntityMeta],
    filter_kind: Option<EntityKind>,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    let mut sorted = LinearGuard::new(Vec::with_capacity(entities.len()), |v| v.drop_with(alloc));
    for ent in entities {
        if filter_kind.map_or(true, |k| ent.id.kind == k) {
            sorted.push(ent);
        }
    }
    sorted.sort_unstable_by(|ea, eb| {
        ea.id
            .kind
            .as_str()
            .cmp(eb.id.kind.as_str())
            .then_with(|| ea.id.id.as_str().cmp(eb.id.id.as_str()))
    });

    let mut list = JsonList::with_capacity_in(sorted.len(), alloc);
    for &entity in sorted.iter() {
        list.push(entity_to_value(entity, alloc));
    }
    Value::List(list)
}

fn symbol_to_value<'a>(record: &SymbolRecord, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut map = Map::with_capacity_in(12, alloc);
    insert_str(&mut map, "name", record.name.as_str(), alloc);
    insert_u64(&mut map, "codepoint", u64::from(record.codepoint), alloc);
    let cp_hex = blaze_own::text::format(alloc, format_args!("U+{:04X}", record.codepoint));
    map.insert(JsonText::from_str_in("codepoint_hex", alloc), Value::Text(cp_hex));

    let mut utf8 = JsonText::with_capacity_in(4, alloc);
    if let Some(ch) = char::from_u32(record.codepoint) {
        utf8.push(ch);
    }
    map.insert(JsonText::from_str_in("utf8", alloc), Value::Text(utf8));

    insert_u64(&mut map, "width", u64::from(record.width_cells), alloc);
    insert_str(&mut map, "kind", record.source.kind_str(), alloc);

    match &record.source {
        SymbolSource::Svg { markup, monochrome } => {
            insert_str(&mut map, "svg", markup.as_str(), alloc);
            insert_bool(&mut map, "monochrome", *monochrome, alloc);
        }
        SymbolSource::FontGlyph { font_name, font_data_b64, codepoint, tint } => {
            if let Some(name) = font_name {
                insert_str(&mut map, "font_name", name.as_str(), alloc);
            }
            if let Some(b64) = font_data_b64 {
                insert_str(&mut map, "font_data_b64", b64.as_str(), alloc);
            }
            insert_u64(&mut map, "glyph_codepoint", u64::from(*codepoint), alloc);
            if let Some(rgba) = tint {
                let color = LinearGuard::new(format_hex_color(*rgba, alloc), |s| s.drop_with(alloc));
                insert_str(&mut map, "tint", color.as_str(), alloc);
            }
        }
        SymbolSource::Png { data_b64 } => {
            insert_str(&mut map, "data_b64", data_b64.as_str(), alloc);
        }
        SymbolSource::Text { text } => {
            insert_str(&mut map, "text", text.as_str(), alloc);
        }
    }

    insert_u64(&mut map, "revision", record.revision, alloc);
    Value::Map(map)
}

fn entity_to_value<'a>(meta: &EntityMeta, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut map = Map::with_capacity_in(11, alloc);
    insert_str(&mut map, "kind", meta.id.kind.as_str(), alloc);
    insert_str(&mut map, "id", meta.id.id.as_str(), alloc);
    if let Some((dev, ino)) = meta.id.parse_file_dev_ino() {
        // Opaque file IDs (including zero-padded numbers) must round-trip
        // without introducing conflicting canonical dev/ino fields.
        if crate::format_u64_pair(dev, ino, &mut [0; 48]) == Some(meta.id.id.as_str()) {
            insert_u64(&mut map, "dev", dev, alloc);
            insert_u64(&mut map, "ino", ino, alloc);
        }
    }
    if let Some(sym) = &meta.symbol {
        insert_str(&mut map, "symbol", sym.as_str(), alloc);
    }
    if let Some(dn) = &meta.display_name {
        insert_str(&mut map, "display_name", dn.as_str(), alloc);
    }
    if let Some(rgba) = meta.color {
        let color = LinearGuard::new(format_hex_color(rgba, alloc), |s| s.drop_with(alloc));
        insert_str(&mut map, "color", color.as_str(), alloc);
    }
    if let Some(badge) = &meta.badge {
        insert_str(&mut map, "badge", badge.as_str(), alloc);
    }
    if let Some(hint) = &meta.hint_path {
        insert_str(&mut map, "hint_path", hint.as_str(), alloc);
    }

    // Both snapshot parsing and registry binding normalize keys before storage.
    let mut attrs_map = Map::with_capacity_in(meta.attrs.len().min(crate::ATTR_RESERVE_LIMIT), alloc);
    for (k, v) in meta.attrs.iter() {
        insert_str(&mut attrs_map, k.as_str(), v.as_str(), alloc);
    }
    map.insert(JsonText::from_str_in("attrs", alloc), Value::Map(attrs_map));
    insert_u64(&mut map, "revision", meta.revision, alloc);
    Value::Map(map)
}

fn parse_symbol_source<'a>(
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<SymbolSource, ApiError> {
    let kind = req_str(map, "kind", alloc)?;
    match kind {
        "svg" => {
            let markup = req_str(map, "svg", alloc)?;
            let monochrome = opt_bool(map, "monochrome", alloc)?.unwrap_or(false);
            let markup = blaze_own::cap::try_to_owned(markup).map_err(ApiError::Allocation)?;
            Ok(SymbolSource::Svg { markup, monochrome })
        }
        "font_glyph" => {
            let font_name = opt_str(map, "font_name", alloc)?;
            let font_data_b64 = opt_str(map, "font_data_b64", alloc)?;
            let codepoint = req_codepoint(map, "glyph_codepoint", alloc)?;
            let tint = opt_hex_color(map, "tint", alloc)?;
            let name = LinearGuard::new(
                font_name.map(|s| blaze_own::cap::try_to_owned(s)).transpose().map_err(ApiError::Allocation)?,
                |s| s.drop_with(alloc),
            );
            let data = font_data_b64.map(|s| blaze_own::cap::try_to_owned(s)).transpose().map_err(ApiError::Allocation)?;
            Ok(SymbolSource::FontGlyph {
                font_name: LinearGuard::dismiss(name),
                font_data_b64: data,
                codepoint,
                tint,
            })
        }
        "png" => {
            let data_b64 = req_str(map, "data_b64", alloc)?;
            Ok(SymbolSource::Png { data_b64: blaze_own::cap::try_to_owned(data_b64).map_err(ApiError::Allocation)? })
        }
        "text" => {
            let text = req_str(map, "text", alloc)?;
            Ok(SymbolSource::Text { text: blaze_own::cap::try_to_owned(text).map_err(ApiError::Allocation)? })
        }
        other => Err(ApiError::InvalidField {
            field: "kind",
            reason: formatted(format_args!("unknown symbol kind `{other}` (expected svg, font_glyph, png, or text)"), alloc),
        }),
    }
}

fn parse_entity_id_from_map<'a>(
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<EntityId, ApiError> {
    let kind_s = req_str(map, "kind", alloc)?;
    let kind = EntityKind::from_str(kind_s).ok_or_else(|| ApiError::InvalidField {
        field: "kind",
        reason: formatted(format_args!("unknown entity kind `{kind_s}`"), alloc),
    })?;
    let id = opt_str(map, "id", alloc)?;
    let dev = opt_u64(map, "dev", alloc)?;
    let ino = opt_u64(map, "ino", alloc)?;
    resolve_entity_id(kind, id, dev, ino, alloc)
}

fn parse_entity<'a>(
    map: &Map<Alloc<'a>>,
    revision: u64,
    alloc: Alloc<'a>,
) -> Result<EntityMeta, ApiError> {
    let mut meta = LinearGuard::new(EntityMeta::new(parse_entity_id_from_map(map, alloc)?), |m| m.drop_with(alloc));
    let symbol = opt_str(map, "symbol", alloc)?;
    let display_name = opt_str(map, "display_name", alloc)?;
    let color = opt_hex_color(map, "color", alloc)?;
    let badge = opt_str(map, "badge", alloc)?;
    let hint_path = opt_str(map, "hint_path", alloc)?;
    let text = |s: Option<&str>| s.map(|s| blaze_own::cap::try_to_owned(s)).transpose().map_err(ApiError::Allocation);
    replace_linear(&mut meta.symbol, text(symbol)?).drop_with(alloc);
    replace_linear(&mut meta.display_name, text(display_name)?).drop_with(alloc);
    replace_linear(&mut meta.badge, text(badge)?).drop_with(alloc);
    replace_linear(&mut meta.hint_path, text(hint_path)?).drop_with(alloc);
    replace_linear(&mut meta.attrs, parse_attrs_map(map, alloc)?).drop_with_alloc_elems(alloc);
    meta.color = color;
    meta.revision = revision;
    Ok(LinearGuard::dismiss(meta))
}

fn parse_attrs_map<'a>(
    map: &Map<Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<Vec<(String, String)>, ApiError> {
    let Some(val) = map.get("attrs") else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(attrs_map) = val.as_map() else {
        return Err(ApiError::InvalidField {
            field: "attrs",
            reason: core::convert::identity::<&str>("expected object mapping string keys to string values").into(),
        });
    };
    let reserve = attrs_map.len().min(crate::ATTR_RESERVE_LIMIT);
    let out = <Vec::<(String, String)> as blaze_own::cap::TryAlloc>::try_reserved(reserve).map_err(blaze_own::AllocFailure::from).map_err(ApiError::Allocation)?;
    let mut out = LinearGuard::new(out, |v| {
        v.drop_with_alloc_elems(alloc)
    });
    for (k, v) in attrs_map.sorted() {
        let Some(s) = v.as_str() else {
            return Err(ApiError::InvalidField {
                field: "attrs",
                reason: formatted(format_args!("attribute `{k}` must be a string"), alloc),
            });
        };
        out.try_reserve(1).map_err(blaze_own::AllocFailure::from).map_err(ApiError::Allocation)?;
        let key = LinearGuard::new(blaze_own::cap::try_to_owned(k).map_err(ApiError::Allocation)?, |k| k.drop_with(alloc));
        let value = blaze_own::cap::try_to_owned(s).map_err(ApiError::Allocation)?;
        out.push((LinearGuard::dismiss(key), value));
    }
    Ok(LinearGuard::dismiss(out))
}

/// Parse compact `;`-separated `k=v` OSC 7770 shorthand into the same `Map` form as JSON-RPC.
fn parse_compact_osc_kv<'a>(
    raw: &[u8],
    alloc: Alloc<'a>,
) -> Result<(Map<Alloc<'a>>, bool), ApiError> {
    let text = core::str::from_utf8(raw).map_err(|error| ApiError::InvalidField {
        field: "payload",
        reason: formatted(format_args!("OSC 7770 payload must be valid UTF-8 ({error})"), alloc),
    })?;

    let mut pairs = LinearGuard::new(Vec::<(&str, &str)>::new(), |v| v.drop_with(alloc));
    let mut op_value: Option<&str> = None;
    for part in text.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(ApiError::InvalidField {
                field: "payload",
                reason: formatted(format_args!("expected `key=value` segment, got `{trimmed}`"), alloc),
            });
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(ApiError::InvalidField {
                field: "payload",
                reason: core::convert::identity::<&str>("empty key in `key=value` segment").into(),
            });
        }
        if key == "op" {
            op_value = Some(v);
        }
        pairs.try_push((key, v), alloc).map_err(|e| ApiError::Allocation(e.why))?;
    }

    // Normalize aliases before sorting. Map keeps a sorted index, so inserting
    // reverse-ordered arbitrary keys directly would shift that index quadratically.
    for pair in pairs.iter_mut() {
        pair.0 = match pair.0 {
            "cp" => "codepoint",
            "png" => "data_b64",
            "name" if op_value == Some("entity.bind") => "display_name",
            key => key,
        };
    }
    pairs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    if pairs.iter().zip(pairs.iter().skip(1)).any(|(a, b)| a.0 == b.0) {
        return Err(ApiError::InvalidField {
            field: "payload",
            reason: core::convert::identity::<&str>("duplicate compact key or alias").into(),
        });
    }
    let mut map = Map::new_in(alloc);
    let mut attrs = Map::new_in(alloc);
    let mut want_reply = false;
    let is_symbol_register = op_value == Some("symbol.register");

    for &(key, val) in pairs.iter() {
        if let Some(attr_key) = key.strip_prefix("attr.") {
            if attr_key.is_empty() {
                return Err(ApiError::InvalidField {
                    field: "attrs",
                    reason: core::convert::identity::<&str>("empty attribute key after `attr.`").into(),
                });
            }
            insert_str(&mut attrs, attr_key, val, alloc);
            continue;
        }
        match key {
            "reply" => {
                want_reply = parse_kv_bool(val, "reply", alloc)?;
            }
            "monochrome" => {
                let b = parse_kv_bool(val, "monochrome", alloc)?;
                insert_bool(&mut map, "monochrome", b, alloc);
            }
            "width" => {
                let n = parse_strict_u64(val).ok_or_else(|| ApiError::InvalidField {
                    field: "width",
                    reason: formatted(format_args!("expected integer, got `{val}`"), alloc),
                })?;
                insert_u64(&mut map, "width", n, alloc);
            }
            "dev" => {
                let n = parse_strict_u64(val).ok_or_else(|| ApiError::InvalidField {
                    field: "dev",
                    reason: formatted(format_args!("expected unsigned integer, got `{val}`"), alloc),
                })?;
                insert_u64(&mut map, "dev", n, alloc);
            }
            "ino" => {
                let n = parse_strict_u64(val).ok_or_else(|| ApiError::InvalidField {
                    field: "ino",
                    reason: formatted(format_args!("expected unsigned integer, got `{val}`"), alloc),
                })?;
                insert_u64(&mut map, "ino", n, alloc);
            }
            other => {
                insert_str(&mut map, other, val, alloc);
            }
        }
    }

    if !attrs.is_empty() {
        if map.contains_key("attrs") {
            return Err(ApiError::InvalidField {
                field: "attrs",
                reason: core::convert::identity::<&str>("cannot combine attrs with attr.*").into(),
            });
        }
        map.insert(JsonText::from_str_in("attrs", alloc), Value::Map(attrs));
    }

    if is_symbol_register && !map.contains_key("kind") {
        let inferred = if map.contains_key("text") {
            Some("text")
        } else if map.contains_key("svg") {
            Some("svg")
        } else if map.contains_key("data_b64") {
            Some("png")
        } else if map.contains_key("glyph_codepoint")
            || map.contains_key("font_name")
            || map.contains_key("font_data_b64")
        {
            Some("font_glyph")
        } else {
            None
        };
        if let Some(kind) = inferred {
            insert_str(&mut map, "kind", kind, alloc);
        }
    }

    Ok((map, want_reply))
}

fn parse_kv_bool(s: &str, field: &'static str, alloc: Alloc<'_>) -> Result<bool, ApiError> {
    match s {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        other => Err(ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected boolean (`true`/`false`/`1`/`0`), got `{other}`"), alloc),
        }),
    }
}

fn req_str<'a, 'm>(
    map: &'m Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<&'m str, ApiError> {
    match map.get(field) {
        Some(v) => v.as_str().ok_or_else(|| ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected string, found {}", v.kind()), alloc),
        }),
        None => Err(ApiError::InvalidField {
            field,
            reason: core::convert::identity::<&str>("missing required field").into(),
        }),
    }
}

fn opt_str<'a, 'm>(
    map: &'m Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<Option<&'m str>, ApiError> {
    match map.get(field) {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => v.as_str().map(Some).ok_or_else(|| ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected string, found {}", v.kind()), alloc),
        }),
    }
}

fn opt_bool<'a>(
    map: &Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<Option<bool>, ApiError> {
    match map.get(field) {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or_else(|| ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected boolean, found {}", v.kind()), alloc),
        }),
    }
}

fn req_u64<'a>(
    map: &Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<u64, ApiError> {
    match map.get(field) {
        Some(v) => v.as_u64().ok_or_else(|| ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected unsigned integer, found {}", v.kind()), alloc),
        }),
        None => Err(ApiError::InvalidField {
            field,
            reason: core::convert::identity::<&str>("missing required field").into(),
        }),
    }
}

fn opt_u64<'a>(
    map: &Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<Option<u64>, ApiError> {
    match map.get(field) {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected unsigned integer, found {}", v.kind()), alloc),
        }),
    }
}

fn req_codepoint<'a>(
    map: &Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<u32, ApiError> {
    match opt_codepoint(map, field, alloc)? {
        Some(cp) => Ok(cp),
        None => Err(ApiError::InvalidField {
            field,
            reason: core::convert::identity::<&str>("missing required codepoint").into(),
        }),
    }
}

fn opt_codepoint<'a>(
    map: &Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<Option<u32>, ApiError> {
    let Some(value) = map.get(field) else { return Ok(None) };
    match value {
        Value::Null => Ok(None),
        Value::Int(n) => {
            let cp = n
                .as_u64()
                .and_then(|u| u32::try_from(u).ok())
                .ok_or_else(|| ApiError::InvalidField {
                    field,
                    reason: core::convert::identity::<&str>("codepoint integer out of u32 range").into(),
                })?;
            Ok(Some(cp))
        }
        Value::Text(s) => {
            let cp = parse_codepoint_str(s.as_str()).ok_or_else(|| ApiError::InvalidField {
                field,
                reason: formatted(format_args!(
                    "invalid codepoint `{}` (expected integer, U+XXXX, or 0xXXXX)",
                    s.as_str()
                ),
                alloc),
            })?;
            Ok(Some(cp))
        }
        Value::Bool(_) | Value::Float(_) | Value::Bytes(_) | Value::List(_) | Value::Map(_) => Err(ApiError::InvalidField {
            field,
            reason: formatted(format_args!("expected integer or string codepoint, found {}", value.kind()), alloc),
        }),
    }
}

fn opt_hex_color<'a>(
    map: &Map<Alloc<'a>>,
    field: &'static str,
    alloc: Alloc<'a>,
) -> Result<Option<[u8; 4]>, ApiError> {
    let Some(raw) = opt_str(map, field, alloc)? else {
        return Ok(None);
    };
    let rgba = parse_hex_color(raw).ok_or_else(|| ApiError::InvalidField {
        field,
        reason: formatted(format_args!("invalid hex color `{raw}` (expected #rrggbb or #rrggbbaa)"), alloc),
    })?;
    Ok(Some(rgba))
}

fn insert_str<'a>(map: &mut Map<Alloc<'a>>, key: &str, val: &str, alloc: Alloc<'a>) {
    map.insert(
        JsonText::from_str_in(key, alloc),
        Value::Text(JsonText::from_str_in(val, alloc)),
    );
}

fn insert_bool<'a>(map: &mut Map<Alloc<'a>>, key: &str, val: bool, alloc: Alloc<'a>) {
    map.insert(JsonText::from_str_in(key, alloc), Value::Bool(val));
}

fn insert_u64<'a>(map: &mut Map<Alloc<'a>>, key: &str, val: u64, alloc: Alloc<'a>) {
    map.insert(JsonText::from_str_in(key, alloc), Value::Int(Int::from_u64(val)));
}

fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}
