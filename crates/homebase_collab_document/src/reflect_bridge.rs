//! The bridge between `bevy_reflect` values and yrs [`Any`] values.
//!
//! This is the load-bearing piece: it lets us store *any* reflected component
//! in the CRDT document generically (keyed by reflect type path), and rebuild
//! it later, without hand-writing a serializer per component. It mirrors how
//! BSN itself resolves components through the type registry.
//!
//! # Patch shape
//!
//! A component becomes a *patch*: a set of `(field, Any)` entries (see
//! [`component_to_patch`]). Two rules keep it simple and merge-friendly:
//! - a **struct** component contributes one entry per top-level field, so
//!   concurrent edits to different fields (e.g. `Transform.translation` vs
//!   `.rotation`) merge cleanly;
//! - any **non-struct** component (enum, tuple-struct, opaque) is stored whole
//!   under the reserved [`VALUE_KEY`], because it cannot be partially edited.
//!
//! Nested compound fields (a `Vec3` inside `Transform.translation`) are encoded
//! as nested [`Any::Map`]/[`Any::Array`] values — one CRDT register per
//! top-level field. Going finer (per-scalar registers) is a future refinement;
//! top-level-field granularity is the meaningful collaboration unit.

use alloc::sync::Arc;
use core::any::TypeId;
use core::hash::BuildHasher;
use std::collections::HashMap;

use anyhow::{Result, bail};
use bevy_reflect::enums::{DynamicEnum, DynamicVariant, VariantInfo};
use bevy_reflect::list::DynamicList;
use bevy_reflect::structs::DynamicStruct;
use bevy_reflect::tuple::DynamicTuple;
use bevy_reflect::tuple_struct::DynamicTupleStruct;
use bevy_reflect::{PartialReflect, ReflectRef, TypeInfo, TypeRegistry};
use yrs::Any;

/// Reserved patch key holding a whole non-struct component value.
pub const VALUE_KEY: &str = "__value";
/// Reserved map key naming the active variant of an encoded enum.
pub const VARIANT_KEY: &str = "__variant";

/// Encode a component into its CRDT patch: a list of `(field, value)` entries.
///
/// # Errors
/// Returns an error if the value contains a kind or scalar type the bridge does
/// not support yet.
pub fn component_to_patch(value: &dyn PartialReflect) -> Result<Vec<(String, Any)>> {
    if let ReflectRef::Struct(s) = value.reflect_ref() {
        let mut fields = Vec::with_capacity(s.field_len());
        for i in 0..s.field_len() {
            let (Some(name), Some(field)) = (s.name_at(i), s.field_at(i)) else {
                bail!("struct field {i} missing name or value");
            };
            fields.push((name.to_owned(), reflect_to_any(field)?));
        }
        Ok(fields)
    } else {
        Ok(vec![(VALUE_KEY.to_owned(), reflect_to_any(value)?)])
    }
}

/// Rebuild a component from its CRDT patch, guided by the target type's info.
///
/// The returned value is a `Dynamic*` proxy with its represented type set, so
/// `T::from_reflect` / `ReflectComponent::apply` accept it.
///
/// # Errors
/// Returns an error if the patch is structurally incompatible with `type_info`.
pub fn patch_to_reflect<S: BuildHasher>(
    type_info: &'static TypeInfo,
    fields: &HashMap<String, Any, S>,
    registry: &TypeRegistry,
) -> Result<Box<dyn PartialReflect>> {
    if let Some(value) = fields.get(VALUE_KEY) {
        return any_to_reflect(type_info, value, registry);
    }
    let TypeInfo::Struct(info) = type_info else {
        bail!(
            "patch for `{}` has no `{VALUE_KEY}` but target is not a struct",
            type_info.type_path()
        );
    };
    let mut out = DynamicStruct::default();
    out.set_represented_type(Some(type_info));
    for (name, value) in fields {
        let Some(field) = info.field(name) else {
            // Unknown field (schema drift) — skip rather than fail the whole apply.
            continue;
        };
        let field_info = field_type_info(field.type_id(), field.type_info(), registry)?;
        out.insert_boxed(name, any_to_reflect(field_info, value, registry)?);
    }
    Ok(Box::new(out))
}

/// Recursively encode a reflected value to a yrs [`Any`] — e.g. to place a
/// single compound field (a `Vec3`) into one CRDT register.
///
/// # Errors
/// Returns an error for unsupported reflect kinds or scalar types.
pub fn value_to_any(value: &dyn PartialReflect) -> Result<Any> {
    reflect_to_any(value)
}

/// Recursively decode a yrs [`Any`] into a `Dynamic*` proxy of the target type,
/// ready for `T::from_reflect` / `ReflectComponent::apply`.
///
/// # Errors
/// Returns an error if the value is structurally incompatible with `type_info`.
pub fn value_from_any(
    type_info: &'static TypeInfo,
    value: &Any,
    registry: &TypeRegistry,
) -> Result<Box<dyn PartialReflect>> {
    any_to_reflect(type_info, value, registry)
}

/// Recursively encode a reflected value to a yrs [`Any`].
fn reflect_to_any(value: &dyn PartialReflect) -> Result<Any> {
    match value.reflect_ref() {
        ReflectRef::Opaque(v) => scalar_to_any(v),
        ReflectRef::Struct(s) => {
            let mut map = HashMap::with_capacity(s.field_len());
            for i in 0..s.field_len() {
                let (Some(name), Some(field)) = (s.name_at(i), s.field_at(i)) else {
                    bail!("struct field {i} missing name or value");
                };
                map.insert(name.to_owned(), reflect_to_any(field)?);
            }
            Ok(Any::Map(Arc::new(map)))
        }
        ReflectRef::TupleStruct(ts) => {
            let mut items = Vec::with_capacity(ts.field_len());
            for i in 0..ts.field_len() {
                let Some(field) = ts.field(i) else {
                    bail!("tuple-struct field {i} missing");
                };
                items.push(reflect_to_any(field)?);
            }
            Ok(Any::Array(items.into()))
        }
        ReflectRef::Tuple(t) => {
            let mut items = Vec::with_capacity(t.field_len());
            for i in 0..t.field_len() {
                let Some(field) = t.field(i) else {
                    bail!("tuple field {i} missing");
                };
                items.push(reflect_to_any(field)?);
            }
            Ok(Any::Array(items.into()))
        }
        ReflectRef::List(l) => {
            let mut items = Vec::with_capacity(l.len());
            for field in l.iter() {
                items.push(reflect_to_any(field)?);
            }
            Ok(Any::Array(items.into()))
        }
        ReflectRef::Array(a) => {
            let mut items = Vec::with_capacity(a.len());
            for field in a.iter() {
                items.push(reflect_to_any(field)?);
            }
            Ok(Any::Array(items.into()))
        }
        ReflectRef::Enum(e) => {
            let mut map = HashMap::with_capacity(e.field_len() + 1);
            map.insert(
                VARIANT_KEY.to_owned(),
                Any::String(Arc::from(e.variant_name())),
            );
            for i in 0..e.field_len() {
                let Some(field) = e.field_at(i) else {
                    bail!("enum field {i} missing");
                };
                // Struct variants have names; tuple/unit use positional keys.
                let key = e
                    .name_at(i)
                    .map_or_else(|| i.to_string(), ToOwned::to_owned);
                map.insert(key, reflect_to_any(field)?);
            }
            Ok(Any::Map(Arc::new(map)))
        }
        _ => bail!("unsupported reflect kind for CRDT encoding"),
    }
}

/// Encode a scalar/opaque leaf to a yrs [`Any`].
fn scalar_to_any(v: &dyn PartialReflect) -> Result<Any> {
    if let Some(b) = v.try_downcast_ref::<bool>() {
        return Ok(Any::Bool(*b));
    }
    if let Some(s) = v.try_downcast_ref::<String>() {
        return Ok(Any::String(Arc::from(s.as_str())));
    }
    // Integers -> BigInt (i64). Floats -> Number (f64).
    if let Some(n) = downcast_int(v) {
        return Ok(Any::BigInt(n));
    }
    if let Some(n) = downcast_float(v) {
        return Ok(Any::Number(n));
    }
    bail!(
        "unsupported scalar type for CRDT encoding: {}",
        v.reflect_type_path()
    )
}

/// Recursively decode a yrs [`Any`] into a `Dynamic*` proxy of the target type.
fn any_to_reflect(
    type_info: &'static TypeInfo,
    value: &Any,
    registry: &TypeRegistry,
) -> Result<Box<dyn PartialReflect>> {
    match type_info {
        TypeInfo::Opaque(info) => scalar_from_any(info.type_id(), info.type_path(), value),
        TypeInfo::Struct(info) => {
            let Any::Map(map) = value else {
                bail!("expected map for struct `{}`", info.type_path());
            };
            let mut out = DynamicStruct::default();
            out.set_represented_type(Some(type_info));
            for (name, entry) in map.iter() {
                let Some(field) = info.field(name) else {
                    continue;
                };
                let field_info = field_type_info(field.type_id(), field.type_info(), registry)?;
                out.insert_boxed(name, any_to_reflect(field_info, entry, registry)?);
            }
            Ok(Box::new(out))
        }
        TypeInfo::TupleStruct(info) => {
            let Any::Array(items) = value else {
                bail!("expected array for tuple-struct `{}`", info.type_path());
            };
            let mut out = DynamicTupleStruct::default();
            out.set_represented_type(Some(type_info));
            for (i, entry) in items.iter().enumerate() {
                let Some(field) = info.field_at(i) else {
                    continue;
                };
                let field_info = field_type_info(field.type_id(), field.type_info(), registry)?;
                out.insert_boxed(any_to_reflect(field_info, entry, registry)?);
            }
            Ok(Box::new(out))
        }
        TypeInfo::Tuple(info) => {
            let Any::Array(items) = value else {
                bail!("expected array for tuple `{}`", info.type_path());
            };
            let mut out = DynamicTuple::default();
            out.set_represented_type(Some(type_info));
            for (i, entry) in items.iter().enumerate() {
                let Some(field) = info.field_at(i) else {
                    continue;
                };
                let field_info = field_type_info(field.type_id(), field.type_info(), registry)?;
                out.insert_boxed(any_to_reflect(field_info, entry, registry)?);
            }
            Ok(Box::new(out))
        }
        TypeInfo::List(info) => {
            let Any::Array(items) = value else {
                bail!("expected array for list `{}`", info.type_path());
            };
            let item_info = field_type_info(info.item_ty().id(), info.item_info(), registry)?;
            let mut out = DynamicList::default();
            out.set_represented_type(Some(type_info));
            for entry in items.iter() {
                out.push_box(any_to_reflect(item_info, entry, registry)?);
            }
            Ok(Box::new(out))
        }
        TypeInfo::Enum(info) => {
            let Any::Map(map) = value else {
                bail!("expected map for enum `{}`", info.type_path());
            };
            let Some(Any::String(variant_name)) = map.get(VARIANT_KEY) else {
                bail!("enum `{}` missing `{VARIANT_KEY}`", info.type_path());
            };
            let Some(variant) = info.variant(variant_name) else {
                bail!(
                    "enum `{}` has no variant `{variant_name}`",
                    info.type_path()
                );
            };
            let dynamic = build_enum_variant(variant, map, registry)?;
            let mut out = DynamicEnum::new(variant_name.as_ref(), dynamic);
            out.set_represented_type(Some(type_info));
            Ok(Box::new(out))
        }
        other => bail!(
            "unsupported target type for CRDT decoding: {}",
            other.type_path()
        ),
    }
}

/// Assemble the [`DynamicVariant`] for a decoded enum value.
fn build_enum_variant(
    variant: &VariantInfo,
    map: &HashMap<String, Any>,
    registry: &TypeRegistry,
) -> Result<DynamicVariant> {
    match variant {
        VariantInfo::Unit(_) => Ok(DynamicVariant::Unit),
        VariantInfo::Struct(info) => {
            let mut out = DynamicStruct::default();
            for i in 0..info.field_len() {
                let Some(field) = info.field_at(i) else {
                    continue;
                };
                let Some(entry) = map.get(field.name()) else {
                    continue;
                };
                let field_info = field_type_info(field.type_id(), field.type_info(), registry)?;
                out.insert_boxed(field.name(), any_to_reflect(field_info, entry, registry)?);
            }
            Ok(DynamicVariant::Struct(out))
        }
        VariantInfo::Tuple(info) => {
            let mut out = DynamicTuple::default();
            for i in 0..info.field_len() {
                let Some(field) = info.field_at(i) else {
                    continue;
                };
                let Some(entry) = map.get(&i.to_string()) else {
                    continue;
                };
                let field_info = field_type_info(field.type_id(), field.type_info(), registry)?;
                out.insert_boxed(any_to_reflect(field_info, entry, registry)?);
            }
            Ok(DynamicVariant::Tuple(out))
        }
    }
}

/// Resolve a child field's static [`TypeInfo`], falling back to the registry
/// when the field does not carry it inline.
fn field_type_info(
    type_id: TypeId,
    inline: Option<&'static TypeInfo>,
    registry: &TypeRegistry,
) -> Result<&'static TypeInfo> {
    if let Some(info) = inline {
        return Ok(info);
    }
    registry
        .get_type_info(type_id)
        .ok_or_else(|| anyhow::anyhow!("no TypeInfo registered for a nested field"))
}

/// Decode a scalar [`Any`] into the concrete leaf type identified by `type_id`.
fn scalar_from_any(
    type_id: TypeId,
    type_path: &str,
    value: &Any,
) -> Result<Box<dyn PartialReflect>> {
    if type_id == TypeId::of::<bool>() {
        return Ok(Box::new(matches!(value, Any::Bool(true))));
    }
    if type_id == TypeId::of::<String>() {
        let s = match value {
            Any::String(s) => s.to_string(),
            _ => bail!("expected string for `{type_path}`"),
        };
        return Ok(Box::new(s));
    }
    if type_id == TypeId::of::<f32>() {
        return Ok(Box::new(any_as_f64(value)? as f32));
    }
    if type_id == TypeId::of::<f64>() {
        return Ok(Box::new(any_as_f64(value)?));
    }
    if type_id == TypeId::of::<i8>() {
        return Ok(Box::new(any_as_i64(value)? as i8));
    }
    if type_id == TypeId::of::<i16>() {
        return Ok(Box::new(any_as_i64(value)? as i16));
    }
    if type_id == TypeId::of::<i32>() {
        return Ok(Box::new(any_as_i64(value)? as i32));
    }
    if type_id == TypeId::of::<i64>() {
        return Ok(Box::new(any_as_i64(value)?));
    }
    if type_id == TypeId::of::<u8>() {
        return Ok(Box::new(any_as_i64(value)? as u8));
    }
    if type_id == TypeId::of::<u16>() {
        return Ok(Box::new(any_as_i64(value)? as u16));
    }
    if type_id == TypeId::of::<u32>() {
        return Ok(Box::new(any_as_i64(value)? as u32));
    }
    if type_id == TypeId::of::<u64>() {
        return Ok(Box::new(any_as_i64(value)? as u64));
    }
    if type_id == TypeId::of::<usize>() {
        return Ok(Box::new(any_as_i64(value)? as usize));
    }
    bail!("unsupported scalar target `{type_path}`")
}

fn downcast_int(v: &dyn PartialReflect) -> Option<i64> {
    macro_rules! try_int {
        ($($t:ty),*) => {$(
            if let Some(n) = v.try_downcast_ref::<$t>() {
                return Some(*n as i64);
            }
        )*};
    }
    try_int!(i8, i16, i32, i64, u8, u16, u32, u64, usize);
    None
}

fn downcast_float(v: &dyn PartialReflect) -> Option<f64> {
    if let Some(n) = v.try_downcast_ref::<f32>() {
        return Some(*n as f64);
    }
    if let Some(n) = v.try_downcast_ref::<f64>() {
        return Some(*n);
    }
    None
}

fn any_as_f64(value: &Any) -> Result<f64> {
    match value {
        Any::Number(n) => Ok(*n),
        Any::BigInt(n) => Ok(*n as f64),
        Any::Bool(b) => Ok(f64::from(*b)),
        _ => bail!("expected number"),
    }
}

fn any_as_i64(value: &Any) -> Result<i64> {
    match value {
        Any::BigInt(n) => Ok(*n),
        Any::Number(n) => Ok(*n as i64),
        Any::Bool(b) => Ok(i64::from(*b)),
        _ => bail!("expected integer"),
    }
}
