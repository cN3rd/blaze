//! Denormalized zero-join Parquet serialization for [`CausalGraph`] via Apache Arrow.
//!
//! Writes all 25 canonical columns with uncompressed pages, directly queryable by DuckDB
//! (`read_parquet('causal.parquet')`) with zero joins.

use blaze_own::cap::VecInCompat;
use blaze_own::cap::VecCompat;
use core::alloc::Allocator;
use core::fmt;

use alloc::{string::String as StdString, sync::Arc, vec::Vec as StdVec};
use arrow_array::{
    Array, ArrayRef, BooleanArray, Int32Array, RecordBatch, RecordBatchOptions,
    StringArray, UInt32Array, UInt64Array,
};
use arrow_schema::{DataType, Field as ArrowField, Schema};
use bytes::Bytes;
use parquet::{
    arrow::{arrow_reader::ParquetRecordBatchReaderBuilder, ArrowWriter},
    errors::ParquetError,
    file::{metadata::KeyValue, properties::WriterProperties},
};
use blaze_int::Int;
use blaze_own::{Alloc, AllocFailure, DropWith, Erased, FixedString, LinearGuard, String, Vec, cap};

use crate::graph::CausalGraph;
use crate::model::{CAUSAL_SCHEMA, CausalMeta, CausalRow, CauseKind, StageKind};

const META_SCHEMA: &str = "blaze.schema";
const META_TABLE: &str = "blaze.table";
const META_TABLE_VALUE: &str = "causal";
const META_REQUEST_GEN: &str = "blaze.causal.request_gen";
const META_WALL_NS: &str = "blaze.causal.wall_ns";
const META_TOTAL_TASKS: &str = "blaze.causal.total_tasks";
const META_CERTIFIED: &str = "blaze.causal.certified";

/// Canonical column names in exact Parquet schema order (25 denormalized columns).
pub const CAUSAL_COLUMN_NAMES: [&str; 25] = [
    "task_idx",
    "task_id",
    "label",
    "crate_name",
    "stage",
    "wave",
    "cause_kind",
    "parent_idx",
    "definer_label",
    "cell_kind",
    "was_digest",
    "now_digest",
    "root_idx",
    "root_label",
    "depth",
    "identical",
    "cells_moved",
    "fanout_direct",
    "fanout_total",
    "wasted_descendants",
    "start_ns",
    "dur_ns",
    "subtree_dur_ns",
    "worker_id",
    "failed",
];

/// Errors produced while encoding or decoding a causal Parquet file.
#[derive(Debug)]
pub enum CausalParquetError {
    /// Underlying Parquet framing, Thrift, page, or codec error.
    Parquet(ParquetError),
    /// The causal graph violates a forest invariant at this column.
    InvalidForest { column: &'static str },
    /// Explicit-allocator storage could not be reserved.
    Allocation { column: &'static str, failure: AllocFailure },
    /// A required footer key-value metadata entry is absent.
    MissingMeta { key: &'static str },
    /// A footer key-value metadata entry failed to parse.
    InvalidMeta { key: &'static str },
    /// Footer `blaze.schema` does not match [`CAUSAL_SCHEMA`] (`"causal.v1"`).
    UnsupportedSchema,
    /// A column's physical/logical Parquet type does not match the `causal.v1` schema.
    ColumnType { column: &'static str },
    /// A non-nullable `causal.v1` column contained a null cell.
    NullValue { column: &'static str, row: usize },
    /// A `stage` or `cause_kind` text cell held an unknown variant name.
    InvalidEnum { column: &'static str, row: usize },
}

impl From<ParquetError> for CausalParquetError {
    fn from(error: ParquetError) -> Self {
        CausalParquetError::Parquet(error)
    }
}

impl fmt::Display for CausalParquetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CausalParquetError::Parquet(e) => write!(f, "causal parquet error: {e}"),
            CausalParquetError::InvalidForest { column } => write!(f, "inconsistent causal forest at `{column}`"),
            CausalParquetError::Allocation { column, failure } => write!(f, "causal column `{column}`: {failure}"),
            CausalParquetError::MissingMeta { key } => {
                write!(f, "causal parquet missing required metadata key `{key}`")
            }
            CausalParquetError::InvalidMeta { key } => {
                write!(f, "causal parquet metadata key `{key}` has an invalid value")
            }
            CausalParquetError::UnsupportedSchema => {
                write!(f, "causal parquet schema does not match `{CAUSAL_SCHEMA}`")
            }
            CausalParquetError::ColumnType { column } => {
                write!(f, "causal parquet column `{column}` has an unexpected type")
            }
            CausalParquetError::NullValue { column, row } => {
                write!(f, "causal parquet column `{column}` has an unexpected null at row {row}")
            }
            CausalParquetError::InvalidEnum { column, row } => {
                write!(f, "causal parquet column `{column}` has an unknown enum variant at row {row}")
            }
        }
    }
}

impl core::error::Error for CausalParquetError {}

fn causal_fields() -> StdVec<ArrowField> {
    use DataType::{Boolean, Int32, UInt32, UInt64, Utf8};
    let types = [
        UInt32, UInt64, Utf8, Utf8, Utf8, UInt32, Utf8, Int32, Utf8, Utf8,
        UInt64, UInt64, UInt32, Utf8, UInt32, Boolean, UInt32, UInt32,
        UInt32, UInt32, UInt64, UInt64, UInt64, UInt32, Boolean,
    ];
    CAUSAL_COLUMN_NAMES.into_iter().zip(types)
        .map(|(name, ty)| ArrowField::new(name, ty, false)).collect()
}

/// Serializes `graph` and `meta` into deterministic, uncompressed Parquet bytes.
pub fn write_causal_parquet<'a, A: Allocator>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    alloc: Alloc<'a>,
) -> Result<Vec<u8, Alloc<'a>>, CausalParquetError> {
    let options = WriterProperties::builder().set_created_by(StdString::from("blaze-causal")).build();
    encode_checked(graph, meta, options, alloc)
}

/// Serializes `graph` and `meta` using caller-specified writer properties.
pub fn write_causal_parquet_with_options<'a, A: Allocator>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    options: WriterProperties,
    alloc: Alloc<'a>,
) -> Result<cap::Vec<u8>, CausalParquetError> {
    // The codec returns an allocator-owning buffer without a safe ownership transfer.
    // Keep the default CLI path zero-copy and convert only for custom options.
    let bytes = encode_checked(graph, meta, options, alloc)?;
    blaze_own::cap::try_to_vec(bytes.as_slice())
        .map_err(|failure| CausalParquetError::Allocation { column: "parquet output", failure: failure.into() })
}

fn encode_checked<'a, A: Allocator>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    options: WriterProperties,
    alloc: Alloc<'a>,
) -> Result<Vec<u8, Alloc<'a>>, CausalParquetError> {
    if meta.schema != CAUSAL_SCHEMA {
        return Err(CausalParquetError::UnsupportedSchema);
    }
    if graph.len() > meta.total_tasks.widen_to::<usize>() {
        return Err(CausalParquetError::InvalidMeta { key: META_TOTAL_TASKS });
    }
    if !graph.is_valid() {
        return Err(CausalParquetError::InvalidForest { column: "task_idx" });
    }
    encode_rows(graph, meta, options, alloc)
}

#[cfg(test)]
pub(super) fn encode_causal_parquet<'a, A: Allocator>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    options: WriterProperties,
    alloc: Alloc<'a>,
) -> Result<Vec<u8, Alloc<'a>>, CausalParquetError> {
    encode_rows(graph, meta, options, alloc)
}

fn encode_rows<'a, A: Allocator>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    options: WriterProperties,
    alloc: Alloc<'a>,
) -> Result<Vec<u8, Alloc<'a>>, CausalParquetError> {
    let rows = graph.rows();

    let schema = Arc::new(Schema::new(causal_fields()));
    let columns: StdVec<ArrayRef> = alloc::vec![
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.task_idx))),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.task_id))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.label.as_str()))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.crate_name.as_str()))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.stage.as_str()))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.wave))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.cause_kind.as_str()))),
        Arc::new(Int32Array::from_iter_values(rows.iter().map(|r| r.parent_idx))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.definer_label.as_str()))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.cell_kind.as_str()))),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.was_digest))),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.now_digest))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.root_idx))),
        Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.root_label.as_str()))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.depth))),
        Arc::new(BooleanArray::from_iter(rows.iter().map(|r| Some(r.identical)))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.cells_moved))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.fanout_direct))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.fanout_total))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.wasted_descendants))),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.start_ns))),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.dur_ns))),
        Arc::new(UInt64Array::from_iter_values(rows.iter().map(|r| r.subtree_dur_ns))),
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.worker_id))),
        Arc::new(BooleanArray::from_iter(rows.iter().map(|r| Some(r.failed)))),
    ];
    let batch = RecordBatch::try_new_with_options(
        Arc::clone(&schema), columns, &RecordBatchOptions::new().with_row_count(Some(rows.len())),
    ).map_err(|_| CausalParquetError::UnsupportedSchema)?;

    // Decimal u64 and u32 metadata fit in 20 and 10 bytes respectively.
    let mut request_gen_s = FixedString::<20>::new();
    let mut wall_ns_s = FixedString::<20>::new();
    let mut total_tasks_s = FixedString::<10>::new();
    blaze_own::text::format_into(&mut request_gen_s, core::format_args!("{}", meta.request_gen));
    blaze_own::text::format_into(&mut wall_ns_s, core::format_args!("{}", meta.wall_ns));
    blaze_own::text::format_into(&mut total_tasks_s, core::format_args!("{}", meta.total_tasks));
    let certified_s = if meta.certified { "true" } else { "false" };

    let metadata = [
        (META_SCHEMA, meta.schema),
        (META_TABLE, META_TABLE_VALUE),
        (META_REQUEST_GEN, request_gen_s.as_str()),
        (META_WALL_NS, wall_ns_s.as_str()),
        (META_TOTAL_TASKS, total_tasks_s.as_str()),
        (META_CERTIFIED, certified_s),
    ];

    let key_values = metadata.into_iter().map(|(key, value)| KeyValue {
        key: StdString::from(key),
        value: Some(StdString::from(value)),
    }).collect();
    let props = options.into_builder()
        .set_key_value_metadata(Some(key_values))
        .build();
    let mut writer = ArrowWriter::try_new(StdVec::new(), schema, Some(props))?;
    writer.write(&batch)?;
    let bytes = writer.into_inner()?;
    Ok(Vec::from_iter_in(bytes, alloc))
}

fn require_meta<'a>(file: &'a parquet::file::metadata::FileMetaData, key: &'static str) -> Result<&'a str, CausalParquetError> {
    let mut entries = file.key_value_metadata().into_iter().flatten().filter(|entry| entry.key == key);
    let entry = entries.next().ok_or(CausalParquetError::MissingMeta { key })?;
    if entries.next().is_some() {
        return Err(CausalParquetError::InvalidMeta { key });
    }
    entry.value.as_deref().ok_or(CausalParquetError::InvalidMeta { key })
}

fn parse_u64_meta(file: &parquet::file::metadata::FileMetaData, key: &'static str) -> Result<u64, CausalParquetError> {
    let text = require_meta(file, key)?;
    if !text.bytes().all(|b| b.is_ascii_digit()) || (text.len() > 1 && text.starts_with('0')) {
        return Err(CausalParquetError::InvalidMeta { key });
    }
    text.parse::<u64>().map_err(|_| CausalParquetError::InvalidMeta { key })
}

fn parse_u32_meta(file: &parquet::file::metadata::FileMetaData, key: &'static str) -> Result<u32, CausalParquetError> {
    parse_u64_meta(file, key)?
        .narrow::<u32>()
        .map_err(|_| CausalParquetError::InvalidMeta { key })
}

fn parse_bool_meta(file: &parquet::file::metadata::FileMetaData, key: &'static str) -> Result<bool, CausalParquetError> {
    match require_meta(file, key)? {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(CausalParquetError::InvalidMeta { key }),
    }
}

fn allocation_error(column: &'static str, failure: AllocFailure) -> CausalParquetError {
    CausalParquetError::Allocation { column, failure }
}

// Strictly decreasing depth proves acyclicity. Thus each child's stored
// totals can be used in its parent's local equation, even in arbitrary
// topological order. Checking every equation proves the totals by induction.
pub(super) fn validate_forest<A: Allocator, B: Allocator + Copy>(
    rows: &[CausalRow<A>],
    alloc: B,
) -> Result<(), CausalParquetError> {
    let corrupt = |column| CausalParquetError::InvalidForest { column };
    if rows.len() > u32::MAX.widen_to::<usize>() {
        return Err(corrupt("task_idx").into());
    }
    let arena = Erased::new(alloc);
    let scratch = arena.handle();
    let mut sums = { 
        let buffer = <cap::Vec<_> as blaze_own::cap::TryAlloc>::try_reserved(rows.len().min(crate::graph::INITIAL_ROWS))
            .map_err(|failure| allocation_error("fanout_total", failure.into()))?;
        buffer
    };
    let mut total_ns = 0u64;
    for row in rows {
        total_ns = total_ns.checked_add(row.dur_ns).ok_or_else(|| corrupt("dur_ns"))?;
        row.start_ns.checked_add(row.dur_ns).ok_or_else(|| corrupt("start_ns"))?;
        sums.push((0u32, 0u32, 0u32, row.dur_ns));
    }
    for (i, row) in rows.iter().enumerate() {
        if row.task_idx.widen_to::<usize>() != i {
            return Err(corrupt("task_idx").into());
        }
        if row.parent_idx == -1 {
            if row.depth != 0 {
                return Err(corrupt("depth").into());
            }
            if row.root_idx != row.task_idx {
                return Err(corrupt("root_idx").into());
            }
            if row.root_label != row.label {
                return Err(corrupt("root_label").into());
            }
        } else {
            let p = row.parent_idx.narrow::<usize>().map_err(|_| corrupt("parent_idx"))?;
            let parent = rows.get(p).ok_or_else(|| corrupt("parent_idx"))?;
            if parent.depth.checked_add(1) != Some(row.depth) {
                return Err(corrupt("depth").into());
            }
            if parent.root_idx != row.root_idx {
                return Err(corrupt("root_idx").into());
            }
            if parent.root_label != row.root_label {
                return Err(corrupt("root_label").into());
            }
            let sum = sums.get_mut(p).ok_or_else(|| corrupt("parent_idx"))?;
            sum.0 = sum.0.checked_add(1).ok_or_else(|| corrupt("fanout_direct"))?;
            sum.1 = sum.1.checked_add(row.fanout_total).and_then(|v| v.checked_add(1))
                .ok_or_else(|| corrupt("fanout_total"))?;
            sum.2 = sum.2.checked_add(row.wasted_descendants)
                .and_then(|v| v.checked_add(u32::from(row.identical)))
                .ok_or_else(|| corrupt("wasted_descendants"))?;
            sum.3 = sum.3.checked_add(row.subtree_dur_ns).ok_or_else(|| corrupt("subtree_dur_ns"))?;
        }
    }
    for (row, &(fanout_direct, fanout_total, wasted_descendants, subtree_dur_ns))
        in rows.iter().zip(sums.iter())
    {
        if fanout_direct != row.fanout_direct {
            return Err(corrupt("fanout_direct").into());
        }
        if fanout_total != row.fanout_total {
            return Err(corrupt("fanout_total").into());
        }
        if wasted_descendants != row.wasted_descendants {
            return Err(corrupt("wasted_descendants").into());
        }
        if subtree_dur_ns != row.subtree_dur_ns {
            return Err(corrupt("subtree_dur_ns").into());
        }
    }
    Ok(())
}

/// Deserializes a causal Parquet file written by [`write_causal_parquet`], validating schema
/// metadata and all 25 canonical columns.
pub fn read_causal_parquet<'a>(
    bytes: &[u8],
    alloc: Alloc<'a>,
) -> Result<(CausalMeta, CausalGraph<Alloc<'a>>), CausalParquetError> {
    if bytes.len() > 1 << 30 {
        return Err(CausalParquetError::InvalidMeta { key: "file_size" });
    }
    let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::copy_from_slice(bytes))?;
    let file = builder.metadata().file_metadata();

    let schema = require_meta(&file, META_SCHEMA)?;
    if schema != CAUSAL_SCHEMA {
        return Err(CausalParquetError::UnsupportedSchema);
    }
    if require_meta(&file, META_TABLE)? != META_TABLE_VALUE {
        return Err(CausalParquetError::InvalidMeta { key: META_TABLE });
    }
    // Check even files with no row groups. A name projection alone would
    // silently select the first occurrence of a duplicate column.
    if builder.schema().fields().len() != CAUSAL_COLUMN_NAMES.len() {
        return Err(CausalParquetError::UnsupportedSchema);
    }
    for ((field, column), actual) in causal_fields().iter().zip(CAUSAL_COLUMN_NAMES)
        .zip(builder.schema().fields().iter()) {
        if actual.as_ref() != field {
            return Err(CausalParquetError::ColumnType { column });
        }
    }

    let request_gen = parse_u64_meta(&file, META_REQUEST_GEN)?;
    let wall_ns = parse_u64_meta(&file, META_WALL_NS)?;
    let total_tasks = parse_u32_meta(&file, META_TOTAL_TASKS)?;
    let certified = parse_bool_meta(&file, META_CERTIFIED)?;
    let meta = CausalMeta::new(request_gen, wall_ns, total_tasks, certified);

    // The codec reserves per-column storage from group.num_rows. Prove
    // counts agree before it allocates, including every required flat leaf.
    let total_rows = file.num_rows().narrow::<u32>()
        .map_err(|_| CausalParquetError::InvalidMeta { key: "num_rows" })?;
    if total_rows > total_tasks {
        return Err(CausalParquetError::InvalidMeta { key: META_TOTAL_TASKS });
    }
    let mut remaining = file.num_rows();
    for group in builder.metadata().row_groups() {
        if group.columns().len() != CAUSAL_COLUMN_NAMES.len() {
            return Err(CausalParquetError::UnsupportedSchema);
        }
        if group.num_rows() <= 0 || group.num_rows() > remaining {
            return Err(CausalParquetError::InvalidMeta { key: "num_rows" });
        }
        remaining -= group.num_rows();
        for chunk in group.columns() {
            if chunk.uncompressed_size() < 0 || chunk.uncompressed_size() > 1 << 30
                || chunk.compressed_size() < 0 || chunk.compressed_size() > 1 << 30
                || chunk.num_values() != group.num_rows()
                || chunk.file_path().is_some()
            {
                return Err(CausalParquetError::InvalidMeta { key: "column_chunk" });
            }
        }
    }
    if remaining != 0 {
        return Err(CausalParquetError::InvalidMeta { key: "num_rows" });
    }

    // Reserve only a bounded prefix from metadata and grow fallibly as rows decode.
    let initial = total_rows.widen_to::<usize>().min(crate::graph::INITIAL_ROWS);
    let buffer = { <cap::Vec<_> as blaze_own::cap::TryAlloc>::try_reserved(initial) }
        .map_err(|failure| allocation_error("task_idx", failure.into()))?;
    let mut rows = buffer;

    let copy_text = |value: Option<&str>, column: &'static str, row: usize| {
        let text = value.ok_or(CausalParquetError::NullValue { column, row })?;
        String::try_from_str_in(text, alloc)
            .map_err(|failure| allocation_error(column, failure))
    };
    let reader = builder.with_batch_size(8192).build()?;
    for batch in reader {
        let batch = batch.map_err(|error| CausalParquetError::Parquet(error.into()))?;
        let [
            task_idx_name, task_id_name, label_name, crate_field_name,
            stage_name, wave_name, cause_kind_name, parent_idx_name,
            definer_label_name, cell_kind_name, was_digest_name, now_digest_name,
            root_idx_name, root_label_name, depth_name, identical_name,
            cells_moved_name, fanout_direct_name, fanout_total_name, wasted_descendants_name,
            start_ns_name, dur_ns_name, subtree_dur_ns_name, worker_id_name,
            failed_name,
        ] = CAUSAL_COLUMN_NAMES;
        macro_rules! column {
            ($index:expr, $array:ty, $name:expr) => {
                batch.column($index).as_any().downcast_ref::<$array>()
                    .ok_or(CausalParquetError::ColumnType { column: $name })?
            };
        }
        let task_idx_col = column!(0, UInt32Array, task_idx_name);
        let task_id_col = column!(1, UInt64Array, task_id_name);
        let label_col = column!(2, StringArray, label_name);
        let crate_col = column!(3, StringArray, crate_field_name);
        let stage_col = column!(4, StringArray, stage_name);
        let wave_col = column!(5, UInt32Array, wave_name);
        let cause_col = column!(6, StringArray, cause_kind_name);
        let parent_col = column!(7, Int32Array, parent_idx_name);
        let definer_col = column!(8, StringArray, definer_label_name);
        let cell_kind_col = column!(9, StringArray, cell_kind_name);
        let was_col = column!(10, UInt64Array, was_digest_name);
        let now_col = column!(11, UInt64Array, now_digest_name);
        let root_idx_col = column!(12, UInt32Array, root_idx_name);
        let root_label_col = column!(13, StringArray, root_label_name);
        let depth_col = column!(14, UInt32Array, depth_name);
        let identical_col = column!(15, BooleanArray, identical_name);
        let cells_moved_col = column!(16, UInt32Array, cells_moved_name);
        let fanout_direct_col = column!(17, UInt32Array, fanout_direct_name);
        let fanout_total_col = column!(18, UInt32Array, fanout_total_name);
        let wasted_col = column!(19, UInt32Array, wasted_descendants_name);
        let start_ns_col = column!(20, UInt64Array, start_ns_name);
        let dur_ns_col = column!(21, UInt64Array, dur_ns_name);
        let subtree_dur_col = column!(22, UInt64Array, subtree_dur_ns_name);
        let worker_col = column!(23, UInt32Array, worker_id_name);
        let failed_col = column!(24, BooleanArray, failed_name);
        if let Some((index, _)) = batch.columns().iter().enumerate().find(|(_, column)| column.null_count() != 0) {
            return Err(CausalParquetError::NullValue { column: CAUSAL_COLUMN_NAMES[index], row: rows.len() });
        }

        for r in 0..batch.num_rows() {
            let abs_row = rows.len();
            let stage_str = stage_col.value(r);
            let stage = StageKind::parse(stage_str).ok_or(CausalParquetError::InvalidEnum { column: stage_name, row: abs_row })?;
            let cause_str = cause_col.value(r);
            let cause_kind = CauseKind::parse(cause_str).ok_or(CausalParquetError::InvalidEnum { column: cause_kind_name, row: abs_row })?;

            let row = CausalRow {
                task_idx: task_idx_col.value(r),
                task_id: task_id_col.value(r),
                label: copy_text(Some(label_col.value(r)), label_name, abs_row)?,
                crate_name: copy_text(Some(crate_col.value(r)), crate_field_name, abs_row)?,
                stage,
                wave: wave_col.value(r),
                cause_kind,
                parent_idx: parent_col.value(r),
                definer_label: copy_text(Some(definer_col.value(r)), definer_label_name, abs_row)?,
                cell_kind: copy_text(Some(cell_kind_col.value(r)), cell_kind_name, abs_row)?,
                was_digest: was_col.value(r),
                now_digest: now_col.value(r),
                root_idx: root_idx_col.value(r),
                root_label: copy_text(Some(root_label_col.value(r)), root_label_name, abs_row)?,
                depth: depth_col.value(r),
                identical: identical_col.value(r),
                cells_moved: cells_moved_col.value(r),
                fanout_direct: fanout_direct_col.value(r),
                fanout_total: fanout_total_col.value(r),
                wasted_descendants: wasted_col.value(r),
                start_ns: start_ns_col.value(r),
                dur_ns: dur_ns_col.value(r),
                subtree_dur_ns: subtree_dur_col.value(r),
                worker_id: worker_col.value(r),
                failed: failed_col.value(r),
            };
            rows.push(row);
        }
    }

    if rows.len() != total_rows.widen_to::<usize>() {
        return Err(CausalParquetError::InvalidMeta { key: "num_rows" });
    }
    validate_forest(rows.as_slice(), alloc)?;
    Ok((meta, CausalGraph::from_validated_rows(rows, alloc)))
}
