//! Layout metadata shared by bstd's reflection, ECS and state schemas.

/// The canonical type tag emitted by Blaze's compile-time field reflection.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TypeTag {
    Bool = 0, I8 = 1, I16 = 2, I32 = 3, I64 = 4, I128 = 5, Isize = 6,
    U8 = 7, U16 = 8, U32 = 9, U64 = 10, U128 = 11, Usize = 12,
    F16 = 13, F32 = 14, F64 = 15, F128 = 16, Char = 17, Str = 18,
    Slice = 19, Array = 20, Tuple = 21, Struct = 22, Enum = 23,
    Union = 24, Record = 25, Ref = 26, Ptr = 27, Fn = 28,
    Never = 29, Opaque = 30,
}

const fn str_eq(a: &str, b: &str) -> bool {
    let mut a = a.as_bytes();
    let mut b = b.as_bytes();
    if a.len() != b.len() { return false; }
    while let (Some((&left, remaining_a)), Some((&right, remaining_b))) =
        (a.split_first(), b.split_first())
    {
        if left != right { return false; }
        a = remaining_a;
        b = remaining_b;
    }
    true
}

impl TypeTag {
    const ALL: [Self; 31] = [
        Self::Bool, Self::I8, Self::I16, Self::I32, Self::I64, Self::I128,
        Self::Isize, Self::U8, Self::U16, Self::U32, Self::U64, Self::U128,
        Self::Usize, Self::F16, Self::F32, Self::F64, Self::F128,
        Self::Char, Self::Str, Self::Slice, Self::Array, Self::Tuple,
        Self::Struct, Self::Enum, Self::Union, Self::Record, Self::Ref,
        Self::Ptr, Self::Fn, Self::Never, Self::Opaque,
    ];

    /// Its lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bool => "bool", Self::I8 => "i8", Self::I16 => "i16",
            Self::I32 => "i32", Self::I64 => "i64", Self::I128 => "i128",
            Self::Isize => "isize", Self::U8 => "u8", Self::U16 => "u16",
            Self::U32 => "u32", Self::U64 => "u64", Self::U128 => "u128",
            Self::Usize => "usize", Self::F16 => "f16", Self::F32 => "f32",
            Self::F64 => "f64", Self::F128 => "f128", Self::Char => "char",
            Self::Str => "str", Self::Slice => "slice", Self::Array => "array",
            Self::Tuple => "tuple", Self::Struct => "struct", Self::Enum => "enum",
            Self::Union => "union", Self::Record => "record", Self::Ref => "ref",
            Self::Ptr => "ptr", Self::Fn => "fn", Self::Never => "never",
            Self::Opaque => "opaque",
        }
    }

    /// Unknown tags are opaque.
    pub const fn from_tag_str(s: &str) -> Self {
        let mut remaining: &[Self] = &Self::ALL;
        while let Some((&tag, rest)) = remaining.split_first() {
            if str_eq(s, tag.as_str()) { return tag; }
            remaining = rest;
        }
        Self::Opaque
    }

    pub const fn is_bool(self) -> bool { matches!(self, Self::Bool) }

    pub const fn is_primitive(self) -> bool {
        matches!(self,
            Self::Bool | Self::I8 | Self::I16 | Self::I32 | Self::I64 |
            Self::I128 | Self::Isize | Self::U8 | Self::U16 | Self::U32 |
            Self::U64 | Self::U128 | Self::Usize | Self::F16 | Self::F32 |
            Self::F64 | Self::F128 | Self::Char | Self::Str)
    }
}

/// The layout of one reflected field, in declaration order.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FieldDesc {
    pub name: &'static str,
    pub index: usize,
    pub offset: usize,
    pub size: usize,
    pub align: usize,
    pub ty_name: &'static str,
    pub type_tag: TypeTag,
}

impl FieldDesc {
    pub const fn new(name: &'static str, index: usize, offset: usize, size: usize,
        align: usize, ty_name: &'static str, type_tag: TypeTag) -> Self {
        Self { name, index, offset, size, align, ty_name, type_tag }
    }

    pub const fn from_raw(name: &'static str, index: usize, offset: usize, size: usize,
        align: usize, ty_name: &'static str, type_tag_str: &'static str) -> Self {
        Self::new(name, index, offset, size, align, ty_name, TypeTag::from_tag_str(type_tag_str))
    }

    pub const fn of<F>(name: &'static str, index: usize, offset: usize,
        ty_name: &'static str, type_tag: TypeTag) -> Self {
        Self::new(name, index, offset, core::mem::size_of::<F>(),
            core::mem::align_of::<F>(), ty_name, type_tag)
    }
}

/// Deterministic layout metadata for a reflected type.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeReflect {
    pub name: &'static str,
    pub size: usize,
    pub align: usize,
    pub schema_hash: u128,
    pub fields: &'static [FieldDesc],
}

impl TypeReflect {
    pub const fn of<T>(name: &'static str, schema_hash: u128,
        fields: &'static [FieldDesc]) -> Self {
        Self { name, size: core::mem::size_of::<T>(),
            align: core::mem::align_of::<T>(), schema_hash, fields }
    }

    pub const fn field_count(&self) -> usize { self.fields.len() }

    pub const fn field_by_name(&self, name: &str) -> Option<FieldDesc> {
        let mut remaining = self.fields;
        while let Some((&field, rest)) = remaining.split_first() {
            if str_eq(field.name, name) { return Some(field); }
            remaining = rest;
        }
        None
    }

    pub const fn total_field_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut remaining = self.fields;
        while let Some((&field, rest)) = remaining.split_first() {
            total = total.saturating_add(field.size);
            remaining = rest;
        }
        total
    }
}

/// Static reflected layout of a type.
pub trait ReflectType: 'static {
    const TYPE_REFLECT: TypeReflect;
}
