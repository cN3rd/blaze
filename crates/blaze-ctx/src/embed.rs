//! Pluggable dense embedding vector store with strict dimension validation and cosine similarity.
//!
//! Dense retrieval is explicitly opted into by passing a query vector in [`crate::QueryOpts`].
//! Dimension mismatches and queries against an empty store are typed errors, never silent fallbacks.

use core::fmt;

use blaze_own::cap::BTreeMap;
use blaze_own::Alloc;
use blaze_tool_rt::guarded::{Guarded, Scratch, guard};
use std::collections::BTreeMap as CacheMap;

use crate::cache_wire::CacheValue;
use crate::Text;
use crate::math::sqrt_f64;
use crate::tree::MAX_CACHE_RESERVE;

/// Errors returned by [`EmbeddingStore`] operations and cosine scoring.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EmbedError {
    /// A vector's length did not match the store's fixed embedding dimension.
    DimensionMismatch { expected: usize, found: usize },
    /// Zero-length vectors cannot be stored or compared.
    EmptyVector,
    /// A vector contained NaN or infinity.
    NonFiniteValue { index: usize },
    /// The cache dimension exceeds the host's addressable size.
    DimensionOverflow { dim: u64, cause: core::num::TryFromIntError },
    DimensionEncoding { dim: usize, cause: core::num::TryFromIntError },
    /// Malformed serialized embedding data in cache.
    MalformedCache,
}

impl fmt::Display for EmbedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            EmbedError::DimensionMismatch { expected, found } => {
                write!(f, "embedding dimension mismatch: expected {expected}, found {found}")
            }
            EmbedError::EmptyVector => f.write_str("embedding vector cannot be empty"),
            EmbedError::NonFiniteValue { index } => {
                write!(f, "embedding vector contains non-finite float at index {index}")
            }
            EmbedError::DimensionOverflow { dim, cause } => write!(f, "invalid embedding dimension {dim}: {cause}"),
            EmbedError::DimensionEncoding { dim, cause } => write!(f, "embedding dimension {dim} cannot be encoded as u64: {cause}"),
            EmbedError::MalformedCache => f.write_str("malformed embedding store in cached index"),
        }
    }
}

impl core::error::Error for EmbedError {}

/// Computes exact cosine similarity in `[-1.0, 1.0]` between two equal-length `f32` vectors.
///
/// Returns `0.0` if either vector has zero L2 norm. Refuses empty vectors, mismatched dimensions,
/// and non-finite components with [`EmbedError`].
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Result<f64, EmbedError> {
    if a.is_empty() {
        return Err(EmbedError::EmptyVector);
    }
    if a.len() != b.len() {
        return Err(EmbedError::DimensionMismatch { expected: a.len(), found: b.len() });
    }
    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;
    for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
        if !x.is_finite() || !y.is_finite() {
            return Err(EmbedError::NonFiniteValue { index: i });
        }
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = sqrt_f64(norm_a) * sqrt_f64(norm_b);
    if denom == 0.0 {
        return Ok(0.0);
    }
    Ok((dot / denom).clamp(-1.0, 1.0))
}

/// Optional fixed-dimension dense vector store keyed by canonical node ID (`crate:...`, `doc:...`, `note:...`).
pub struct EmbeddingStore<'a> {
    dim: usize,
    vectors: Guarded<'a, BTreeMap<Text<'a>, Scratch<f32>>>,
}

impl<'a> EmbeddingStore<'a> {
    /// Creates an empty store; the first [`insert`](Self::insert) fixes its dimension.
    pub fn new_in(alloc: Alloc<'a>) -> Self {
        Self::with_dim_in(0, alloc)
    }

    /// Creates an empty store pre-configured with an expected vector dimension.
    pub fn with_dim_in(dim: usize, alloc: Alloc<'a>) -> Self {
        Self { dim, vectors: guard(BTreeMap::new(), alloc) }
    }

    /// Fixed vector dimension (`0` when empty and unconfigured).
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Number of stored node embeddings.
    pub fn len(&self) -> usize {
        self.vectors.0.len()
    }

    /// Whether the store holds no vectors.
    pub fn is_empty(&self) -> bool {
        self.vectors.0.is_empty()
    }

    pub(crate) fn node_ids(&self) -> impl Iterator<Item = &str> {
        self.vectors.0.iter().map(|(id, _)| id.as_str())
    }

    pub(crate) fn validate_cache_dim(dim: usize) -> Result<(), EmbedError> {
        core::alloc::Layout::array::<f32>(dim).map(|_| ()).map_err(|_| EmbedError::MalformedCache)
    }

    /// Inserts or replaces the embedding vector for `node_id`.
    pub fn insert(&mut self, node_id: &str, vec: &[f32]) -> Result<(), EmbedError> {
        if node_id.trim().is_empty() {
            return Err(EmbedError::MalformedCache);
        }
        self.validate_query(vec)?;
        let mut owned = Scratch::with_capacity(vec.len().min(MAX_CACHE_RESERVE), Alloc::global());
        owned.extend_from_slice(vec);
        self.vectors.0.insert(Text::from_str(node_id), owned);
        self.dim = vec.len();
        Ok(())
    }

    /// Looks up the embedding vector for `node_id`.
    pub fn get(&self, node_id: &str) -> Option<&[f32]> {
        self.vectors.0.get(node_id).map(|v| v.as_slice())
    }

    /// Validates a dense query vector against this store's dimension.
    pub fn validate_query(&self, query: &[f32]) -> Result<(), EmbedError> {
        if query.is_empty() {
            return Err(EmbedError::EmptyVector);
        }
        if self.dim != 0 && query.len() != self.dim {
            return Err(EmbedError::DimensionMismatch { expected: self.dim, found: query.len() });
        }
        for (i, &v) in query.iter().enumerate() {
            if !v.is_finite() {
                return Err(EmbedError::NonFiniteValue { index: i });
            }
        }
        Ok(())
    }

    /// Computes cosine similarity between `node_id`'s stored vector and `query`.
    /// Returns `Ok(None)` if `node_id` has no stored vector (after validating `query`).
    pub fn cosine(&self, node_id: &str, query: &[f32]) -> Result<Option<f64>, EmbedError> {
        self.validate_query(query)?;
        match self.get(node_id) {
            Some(stored) => cosine_similarity(stored, query).map(Some),
            None => Ok(None),
        }
    }

    /// Encode finite vectors as little-endian `f32` CBOR byte strings.
    pub(crate) fn to_cache_value(&self) -> Result<CacheValue, EmbedError> {
        let dim = u64::try_from(self.dim).map_err(|cause| EmbedError::DimensionEncoding { dim: self.dim, cause })?;
        let mut root = CacheMap::new();
        drop(root.insert("dim".to_owned(), CacheValue::UInt(dim)));
        let mut vecs = CacheMap::new();
        for (k, v) in self.vectors.0.iter() {
            let byte_len = core::mem::size_of_val(v.as_slice());
            let mut bytes = Vec::with_capacity(byte_len.min(MAX_CACHE_RESERVE));
            for (index, &f) in v.as_slice().iter().enumerate() {
                if !f.is_finite() {
                    return Err(EmbedError::NonFiniteValue { index });
                }
                bytes.extend_from_slice(&f.to_le_bytes());
            }
            drop(vecs.insert(k.as_str().to_owned(), CacheValue::Bytes(bytes)));
        }
        drop(root.insert("vectors".to_owned(), CacheValue::Map(vecs)));
        Ok(CacheValue::Map(root))
    }

    /// Decode the cache's bounded, byte-exact embedding wire fields.
    pub(crate) fn from_cache_value(value: &CacheValue, alloc: Alloc<'a>) -> Result<Self, EmbedError> {
        let CacheValue::Map(map) = value else {
            return Err(EmbedError::MalformedCache);
        };
        let Some(CacheValue::UInt(dim)) = map.get("dim") else {
            return Err(EmbedError::MalformedCache);
        };
        let dim = usize::try_from(*dim).map_err(|cause| EmbedError::DimensionOverflow { dim: *dim, cause })?;
        Self::validate_cache_dim(dim)?;
        let Some(CacheValue::Map(vecs_map)) = map.get("vectors") else {
            return Err(EmbedError::MalformedCache);
        };
        let mut store = Self::with_dim_in(dim, alloc);
        for (k, v) in vecs_map.iter() {
            let CacheValue::Bytes(raw) = v else {
                return Err(EmbedError::MalformedCache);
            };
            if raw.is_empty() {
                return Err(EmbedError::EmptyVector);
            }
            if k.trim().is_empty() || dim == 0 || raw.len() % 4 != 0 {
                return Err(EmbedError::MalformedCache);
            }
            let found = raw.len() / 4;
            if found != dim {
                return Err(EmbedError::DimensionMismatch { expected: dim, found });
            }
            let mut floats = Scratch::with_capacity(found.min(MAX_CACHE_RESERVE), Alloc::global());
            let mut wire = bstd::safety::WireSlice::new(raw.as_slice());
            for index in 0..found {
                let bits = wire.take_u32_le().ok_or(EmbedError::MalformedCache)?;
                let value = f32::from_bits(bits);
                if !value.is_finite() {
                    return Err(EmbedError::NonFiniteValue { index });
                }
                floats.push(value);
            }
            store.vectors.0.insert(Text::from_str(k), floats);
        }
        Ok(store)
    }

    /// Clones this store into another allocator.
    pub fn clone_in<'b>(&self, alloc: Alloc<'b>) -> EmbeddingStore<'b> {
        self.clone_filtered_in(alloc, |_| true)
    }

    /// A subset of this store preserves its validated dimension and finite values.
    pub(crate) fn clone_filtered_in<'b>(
        &self,
        alloc: Alloc<'b>,
        keep: impl Fn(&str) -> bool,
    ) -> EmbeddingStore<'b> {
        let mut out = EmbeddingStore::with_dim_in(self.dim, alloc);
        for (k, v) in self.vectors.0.iter().filter(|(k, _)| keep(k.as_str())) {
            let mut owned = Scratch::with_capacity(v.len().min(MAX_CACHE_RESERVE), Alloc::global());
            owned.extend_from_slice(v.as_slice());
            out.vectors.0.insert(Text::from_str(k.as_str()), owned);
        }
        out
    }
}
