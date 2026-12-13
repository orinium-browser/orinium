//! TypedArray 組み込みオブジェクト
//!
//! %TypedArray% intrinsic と各派生コンストラクタ（Uint8Array 等）を実装。
//! newTarget の伝播にも対応し、サブクラスからの super() 呼び出しをサポートする。

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::{JSError, JSResult};
use crate::value::JSValue;
use crate::value::jsobject::{JSObject, Property};
use crate::vm::VM;

// ---- タイプ定義 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypedArrayType {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl TypedArrayType {
    fn element_size(self) -> usize {
        match self {
            TypedArrayType::Int8 | TypedArrayType::Uint8 | TypedArrayType::Uint8Clamped => 1,
            TypedArrayType::Int16 | TypedArrayType::Uint16 => 2,
            TypedArrayType::Int32 | TypedArrayType::Uint32 | TypedArrayType::Float32 => 4,
            TypedArrayType::Float64 | TypedArrayType::BigInt64 | TypedArrayType::BigUint64 => 8,
        }
    }

    fn name(self) -> &'static str {
        match self {
            TypedArrayType::Int8 => "Int8Array",
            TypedArrayType::Uint8 => "Uint8Array",
            TypedArrayType::Uint8Clamped => "Uint8ClampedArray",
            TypedArrayType::Int16 => "Int16Array",
            TypedArrayType::Uint16 => "Uint16Array",
            TypedArrayType::Int32 => "Int32Array",
            TypedArrayType::Uint32 => "Uint32Array",
            TypedArrayType::Float32 => "Float32Array",
            TypedArrayType::Float64 => "Float64Array",
            TypedArrayType::BigInt64 => "BigInt64Array",
            TypedArrayType::BigUint64 => "BigUint64Array",
        }
    }
}

const ALL_TYPES: [TypedArrayType; 11] = [
    TypedArrayType::Int8,
    TypedArrayType::Uint8,
    TypedArrayType::Uint8Clamped,
    TypedArrayType::Int16,
    TypedArrayType::Uint16,
    TypedArrayType::Int32,
    TypedArrayType::Uint32,
    TypedArrayType::Float32,
    TypedArrayType::Float64,
    TypedArrayType::BigInt64,
    TypedArrayType::BigUint64,
];

// ---- 内部プロパティキー ----

const TA_TYPE: &str = "__ta_type__";
const TA_BUFFER: &str = "buffer";
const TA_BYTE_OFFSET: &str = "byteOffset";
const TA_BYTE_LENGTH: &str = "byteLength";
const TA_LENGTH: &str = "length";
const TA_DATA_OWNER: &str = "__ta_data_owner__";
const TA_BYTE_OFFSET_INTERNAL: &str = "__ta_byte_offset__";

// ---- ヘルパー関数 ----

fn ta_receiver(args: &[JSValue], method: &str) -> JSResult<Rc<RefCell<JSObject>>> {
    match args.first() {
        Some(value) if value.clone().is_object() => Ok(value.as_object().unwrap()),
        _ => Err(JSError::TypeError(format!(
            "TypedArray.prototype.{method}: invalid receiver"
        ))),
    }
}

fn ta_get_type(object: &Rc<RefCell<JSObject>>) -> JSResult<TypedArrayType> {
    let borrowed = object.borrow();
    let prop_val = borrowed.get(TA_TYPE);
    let type_str = prop_val
        .as_string()
        .ok_or_else(|| JSError::TypeError("TypedArray: missing internal type".to_string()))?;
    match type_str {
        "Int8Array" => Ok(TypedArrayType::Int8),
        "Uint8Array" => Ok(TypedArrayType::Uint8),
        "Uint8ClampedArray" => Ok(TypedArrayType::Uint8Clamped),
        "Int16Array" => Ok(TypedArrayType::Int16),
        "Uint16Array" => Ok(TypedArrayType::Uint16),
        "Int32Array" => Ok(TypedArrayType::Int32),
        "Uint32Array" => Ok(TypedArrayType::Uint32),
        "Float32Array" => Ok(TypedArrayType::Float32),
        "Float64Array" => Ok(TypedArrayType::Float64),
        "BigInt64Array" => Ok(TypedArrayType::BigInt64),
        "BigUint64Array" => Ok(TypedArrayType::BigUint64),
        _ => Err(JSError::TypeError(format!(
            "TypedArray: unknown type '{type_str}'"
        ))),
    }
}

fn ta_get_byte_offset(object: &Rc<RefCell<JSObject>>) -> usize {
    object.borrow().get(TA_BYTE_OFFSET_INTERNAL).to_number() as usize
}

fn ta_data_owner(object: &Rc<RefCell<JSObject>>) -> Rc<RefCell<JSObject>> {
    object
        .borrow()
        .get(TA_DATA_OWNER)
        .as_object()
        .unwrap_or_else(|| Rc::clone(object))
}

// バッファから値を読み出す（リトルエンディアン）
fn read_value(data: &[u8], offset: usize, ty: TypedArrayType) -> f64 {
    let size = ty.element_size();
    let bytes = &data[offset..offset + size];
    match ty {
        TypedArrayType::Int8 => bytes[0] as i8 as f64,
        TypedArrayType::Uint8 => bytes[0] as f64,
        TypedArrayType::Uint8Clamped => bytes[0] as f64,
        TypedArrayType::Int16 => i16::from_le_bytes([bytes[0], bytes[1]]) as f64,
        TypedArrayType::Uint16 => u16::from_le_bytes([bytes[0], bytes[1]]) as f64,
        TypedArrayType::Int32 => {
            i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        TypedArrayType::Uint32 => {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        TypedArrayType::Float32 => {
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        TypedArrayType::Float64 => f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
        TypedArrayType::BigInt64 => i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]) as f64,
        TypedArrayType::BigUint64 => u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]) as f64,
    }
}

fn write_value(data: &mut [u8], offset: usize, ty: TypedArrayType, value: f64) {
    let size = ty.element_size();
    let bytes = &mut data[offset..offset + size];
    match ty {
        TypedArrayType::Int8 => bytes[0] = value as i8 as u8,
        TypedArrayType::Uint8 => bytes[0] = value as u8,
        TypedArrayType::Uint8Clamped => {
            let v = value.round().clamp(0.0, 255.0);
            bytes[0] = v as u8;
        }
        TypedArrayType::Int16 => {
            let v = value as i16;
            let b = v.to_le_bytes();
            bytes[0] = b[0];
            bytes[1] = b[1];
        }
        TypedArrayType::Uint16 => {
            let v = value as u16;
            let b = v.to_le_bytes();
            bytes[0] = b[0];
            bytes[1] = b[1];
        }
        TypedArrayType::Int32 => {
            let v = value as i32;
            let b = v.to_le_bytes();
            bytes.copy_from_slice(&b);
        }
        TypedArrayType::Uint32 => {
            let v = value as u32;
            let b = v.to_le_bytes();
            bytes.copy_from_slice(&b);
        }
        TypedArrayType::Float32 => {
            let b = (value as f32).to_le_bytes();
            bytes.copy_from_slice(&b);
        }
        TypedArrayType::Float64 => {
            let b = value.to_le_bytes();
            bytes.copy_from_slice(&b);
        }
        TypedArrayType::BigInt64 => {
            let v = value as i64;
            let b = v.to_le_bytes();
            bytes.copy_from_slice(&b);
        }
        TypedArrayType::BigUint64 => {
            let v = value as u64;
            let b = v.to_le_bytes();
            bytes.copy_from_slice(&b);
        }
    }
}

// ---- コンストラクタ ----

fn allocate_typed_array(count: usize, element_size: usize) -> JSResult<Vec<u8>> {
    let invalid = || JSError::RangeError("Invalid typed array length".into());
    let size = count.checked_mul(element_size).ok_or_else(invalid)?;
    let mut data = Vec::new();
    data.try_reserve_exact(size).map_err(|_| invalid())?;
    data.resize(size, 0);
    Ok(data)
}

fn typed_array_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let this = args.first().cloned().unwrap_or(JSValue::undefined());
    let new_target = vm.current_new_target();

    let this_object = this
        .as_object()
        .ok_or_else(|| JSError::TypeError("TypedArray constructor: invalid this".to_string()))?;

    // newTarget からタイプを決定（サブクラス対応）
    let ty = new_target
        .as_object()
        .and_then(|obj| {
            let borrowed = obj.borrow();
            borrowed.get(TA_TYPE).as_string().and_then(|s| match s {
                "Int8" => Some(TypedArrayType::Int8),
                "Uint8" => Some(TypedArrayType::Uint8),
                "Uint8Clamped" => Some(TypedArrayType::Uint8Clamped),
                "Int16" => Some(TypedArrayType::Int16),
                "Uint16" => Some(TypedArrayType::Uint16),
                "Int32" => Some(TypedArrayType::Int32),
                "Uint32" => Some(TypedArrayType::Uint32),
                "Float32" => Some(TypedArrayType::Float32),
                "Float64" => Some(TypedArrayType::Float64),
                "BigInt64" => Some(TypedArrayType::BigInt64),
                "BigUint64" => Some(TypedArrayType::BigUint64),
                _ => None,
            })
        })
        .ok_or_else(|| {
            JSError::TypeError("TypedArray constructor: unknown typed array type".to_string())
        })?;

    let element_size = ty.element_size();
    let this_obj = this_object; // Rc<RefCell<JSObject>>

    // 引数の処理
    let arg1 = args.get(1).cloned().unwrap_or(JSValue::from_number(0.0));

    if arg1.is_object() {
        let arg_obj = arg1.as_object().unwrap();

        // ArrayBuffer かどうかチェック
        let is_array_buffer = arg_obj.borrow().get_binary_data().is_some();

        if is_array_buffer {
            // new TypedArray(arrayBuffer, byteOffset, length)
            let byte_offset_val = args.get(2).cloned().unwrap_or(JSValue::from_number(0.0));
            let byte_offset = byte_offset_val.to_number() as usize;

            let length_val = args.get(3).cloned().unwrap_or(JSValue::undefined());
            let element_count = if length_val.is_undefined() {
                let buffer_len = arg_obj.borrow().binary_data_len();
                if byte_offset > buffer_len {
                    return Err(JSError::RangeError("Invalid byte offset".to_string()));
                }
                (buffer_len - byte_offset) / element_size
            } else {
                length_val.to_number() as usize
            };

            let buffer_data_len = arg_obj.borrow().binary_data_len();
            if byte_offset > buffer_data_len
                || element_count > (buffer_data_len - byte_offset) / element_size
            {
                return Err(JSError::RangeError(
                    "Invalid typed array length".to_string(),
                ));
            }

            this_obj
                .borrow_mut()
                .set(TA_BUFFER.to_string(), arg1.clone());
            this_obj.borrow_mut().set(
                TA_BYTE_OFFSET.to_string(),
                JSValue::from_number(byte_offset as f64),
            );
            this_obj.borrow_mut().set(
                TA_BYTE_OFFSET_INTERNAL.to_string(),
                JSValue::from_number(byte_offset as f64),
            );
            this_obj.borrow_mut().set(
                TA_BYTE_LENGTH.to_string(),
                JSValue::from_number((element_count * element_size) as f64),
            );
            this_obj.borrow_mut().set(
                TA_LENGTH.to_string(),
                JSValue::from_number(element_count as f64),
            );
            this_obj
                .borrow_mut()
                .set(TA_TYPE.to_string(), JSValue::from_str(ty.name()));
            this_obj
                .borrow_mut()
                .set(TA_DATA_OWNER.to_string(), arg1.clone());
        } else if !arg_obj.borrow().get(TA_TYPE).is_undefined() {
            // new TypedArray(typedArray) - 他のタイプド配列からコピー
            let src_type = ta_get_type(&arg_obj)?;
            let src_len = arg_obj.borrow().get(TA_LENGTH).to_number() as usize;
            let src_offset = ta_get_byte_offset(&arg_obj);
            let src_owner = ta_data_owner(&arg_obj);
            let src_data = src_owner.borrow().get_binary_data().unwrap();
            let src_data = src_data.borrow();

            // 新しいバッファを確保（自前データ）
            let mut new_data = allocate_typed_array(src_len, element_size)?;
            let src_element_size = src_type.element_size();

            for i in 0..src_len {
                let v = read_value(&src_data, src_offset + i * src_element_size, src_type);
                write_value(&mut new_data, i * element_size, ty, v);
            }

            this_obj.borrow_mut().set_binary_data(new_data);
            this_obj
                .borrow_mut()
                .set(TA_BUFFER.to_string(), JSValue::undefined());
            this_obj
                .borrow_mut()
                .set(TA_BYTE_OFFSET.to_string(), JSValue::from_number(0.0));
            this_obj.borrow_mut().set(
                TA_BYTE_OFFSET_INTERNAL.to_string(),
                JSValue::from_number(0.0),
            );
            this_obj.borrow_mut().set(
                TA_BYTE_LENGTH.to_string(),
                JSValue::from_number((src_len * element_size) as f64),
            );
            this_obj
                .borrow_mut()
                .set(TA_LENGTH.to_string(), JSValue::from_number(src_len as f64));
            this_obj
                .borrow_mut()
                .set(TA_TYPE.to_string(), JSValue::from_str(ty.name()));
            this_obj.borrow_mut().set(
                TA_DATA_OWNER.to_string(),
                JSValue::from_object(Rc::clone(&this_obj)),
            );
        } else {
            // new TypedArray(iterable / arrayLike)
            // 反復可能または配列風オブジェクトから要素を読み取る
            let len = arg_obj.borrow().get("length").to_number() as usize;
            let mut new_data = allocate_typed_array(len, element_size)?;
            for i in 0..len {
                let v = arg_obj.borrow().get_index(i).to_number();
                write_value(&mut new_data, i * element_size, ty, v);
            }

            this_obj.borrow_mut().set_binary_data(new_data);
            this_obj
                .borrow_mut()
                .set(TA_BUFFER.to_string(), JSValue::undefined());
            this_obj
                .borrow_mut()
                .set(TA_BYTE_OFFSET.to_string(), JSValue::from_number(0.0));
            this_obj.borrow_mut().set(
                TA_BYTE_OFFSET_INTERNAL.to_string(),
                JSValue::from_number(0.0),
            );
            this_obj.borrow_mut().set(
                TA_BYTE_LENGTH.to_string(),
                JSValue::from_number((len * element_size) as f64),
            );
            this_obj
                .borrow_mut()
                .set(TA_LENGTH.to_string(), JSValue::from_number(len as f64));
            this_obj
                .borrow_mut()
                .set(TA_TYPE.to_string(), JSValue::from_str(ty.name()));
            this_obj.borrow_mut().set(
                TA_DATA_OWNER.to_string(),
                JSValue::from_object(Rc::clone(&this_obj)),
            );
        }
    } else {
        // new TypedArray(length) または new TypedArray()
        let length = arg1.to_number();
        if !length.is_finite() || length < 0.0 || length.fract() != 0.0 {
            return Err(JSError::RangeError(
                "Invalid typed array length".to_string(),
            ));
        }
        let element_count = length as usize;
        let new_data = allocate_typed_array(element_count, element_size)?;

        this_obj.borrow_mut().set_binary_data(new_data);
        this_obj
            .borrow_mut()
            .set(TA_BUFFER.to_string(), JSValue::undefined());
        this_obj
            .borrow_mut()
            .set(TA_BYTE_OFFSET.to_string(), JSValue::from_number(0.0));
        this_obj.borrow_mut().set(
            TA_BYTE_OFFSET_INTERNAL.to_string(),
            JSValue::from_number(0.0),
        );
        this_obj.borrow_mut().set(
            TA_BYTE_LENGTH.to_string(),
            JSValue::from_number((element_count * element_size) as f64),
        );
        this_obj.borrow_mut().set(
            TA_LENGTH.to_string(),
            JSValue::from_number(element_count as f64),
        );
        this_obj
            .borrow_mut()
            .set(TA_TYPE.to_string(), JSValue::from_str(ty.name()));
        this_obj.borrow_mut().set(
            TA_DATA_OWNER.to_string(),
            JSValue::from_object(Rc::clone(&this_obj)),
        );
    }

    Ok(JSValue::undefined())
}

// ---- プロトタイプメソッド ----

fn ta_getter(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let object = ta_receiver(&args, "__get__")?;
    let ty = ta_get_type(&object)?;
    let element_size = ty.element_size();
    let index = args.get(1).map(|v| v.to_number() as usize).unwrap_or(0);
    let length = object.borrow().get(TA_LENGTH).to_number() as usize;

    if index >= length {
        return Ok(JSValue::undefined());
    }

    let owner = ta_data_owner(&object);
    let offset = ta_get_byte_offset(&object);
    let data = owner.borrow().get_binary_data().unwrap();
    let data = data.borrow();

    let byte_offset = offset + index * element_size;
    Ok(JSValue::from_number(read_value(&data, byte_offset, ty)))
}

fn ta_setter(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let object = ta_receiver(&args, "__set__")?;
    let ty = ta_get_type(&object)?;
    let element_size = ty.element_size();
    let index = args.get(1).map(|v| v.to_number() as usize).unwrap_or(0);
    let value = args
        .get(2)
        .cloned()
        .unwrap_or(JSValue::from_number(0.0))
        .to_number();
    let length = object.borrow().get(TA_LENGTH).to_number() as usize;

    if index >= length {
        return Ok(JSValue::undefined());
    }

    let owner = ta_data_owner(&object);
    let offset = ta_get_byte_offset(&object);
    let data = owner.borrow().get_binary_data().unwrap();
    let mut data = data.borrow_mut();

    let byte_offset = offset + index * element_size;
    write_value(&mut data, byte_offset, ty, value);

    Ok(JSValue::from_number(value))
}

fn ta_subarray(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let object = ta_receiver(&args, "subarray")?;
    let ty = ta_get_type(&object)?;
    let element_size = ty.element_size();
    let length = object.borrow().get(TA_LENGTH).to_number() as usize;
    let byte_offset = ta_get_byte_offset(&object);

    let start = args.get(1).map(|v| v.to_number() as isize).unwrap_or(0);
    let end = args
        .get(2)
        .map(|v| v.to_number() as isize)
        .unwrap_or(length as isize);

    let start = if start < 0 {
        (length as isize + start).max(0)
    } else {
        start.min(length as isize)
    } as usize;
    let end = if end < 0 {
        (length as isize + end).max(0)
    } else {
        end.min(length as isize)
    } as usize;

    let new_length = end.saturating_sub(start);
    let new_byte_offset = byte_offset + start * element_size;

    // newTarget を使って新しいインスタンスを作成
    let _new_target = vm.current_new_target();

    let mut result = JSObject::new();
    result.set_binary_data(vec![]); // プレースホルダー（実際のデータはオーナー経由）

    // コンストラクタを呼び出して適切なプロトタイプを持つオブジェクトを得る
    // ここでは簡易的に、this と同じタイプのプロトタイプを使用
    let this_proto = object.borrow().get_prototype();

    result.set_prototype(this_proto);
    result.set(TA_TYPE.to_string(), JSValue::from_str(ty.name()));
    result.set(
        TA_BUFFER.to_string(),
        object.borrow().get(TA_BUFFER).clone(),
    );
    result.set(
        TA_BYTE_OFFSET.to_string(),
        JSValue::from_number(new_byte_offset as f64),
    );
    result.set(
        TA_BYTE_OFFSET_INTERNAL.to_string(),
        JSValue::from_number(new_byte_offset as f64),
    );
    result.set(
        TA_BYTE_LENGTH.to_string(),
        JSValue::from_number((new_length * element_size) as f64),
    );
    result.set(
        TA_LENGTH.to_string(),
        JSValue::from_number(new_length as f64),
    );
    result.set(
        TA_DATA_OWNER.to_string(),
        JSValue::from_object(ta_data_owner(&object)),
    );

    Ok(JSValue::from_object(Rc::new(RefCell::new(result))))
}

fn ta_set(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let object = ta_receiver(&args, "set")?;
    let ty = ta_get_type(&object)?;
    let element_size = ty.element_size();
    let length = object.borrow().get(TA_LENGTH).to_number() as usize;
    let byte_offset = ta_get_byte_offset(&object);

    let source = args.get(1).cloned().unwrap_or(JSValue::undefined());
    let offset_val = args.get(2).cloned().unwrap_or(JSValue::from_number(0.0));
    let target_offset = offset_val.to_number() as usize;

    if source.is_object() {
        let source_obj = source.as_object().unwrap();

        // ソースが TypedArray かどうか
        let source_borrowed = source_obj.borrow();
        let source_type_val = source_borrowed.get(TA_TYPE);
        let source_type = source_type_val.as_string().map(|s| s.to_string());
        let source_is_typed = source_type.is_some();

        if source_is_typed {
            let src_ty = match source_type.as_deref() {
                Some("Int8") => TypedArrayType::Int8,
                Some("Uint8") => TypedArrayType::Uint8,
                Some("Uint8Clamped") => TypedArrayType::Uint8Clamped,
                Some("Int16") => TypedArrayType::Int16,
                Some("Uint16") => TypedArrayType::Uint16,
                Some("Int32") => TypedArrayType::Int32,
                Some("Uint32") => TypedArrayType::Uint32,
                Some("Float32") => TypedArrayType::Float32,
                Some("Float64") => TypedArrayType::Float64,
                Some("BigInt64") => TypedArrayType::BigInt64,
                Some("BigUint64") => TypedArrayType::BigUint64,
                _ => return Err(JSError::TypeError("Invalid typed array type".to_string())),
            };
            let owner = ta_data_owner(&object);
            let src_len = source_obj.borrow().get(TA_LENGTH).to_number() as usize;
            let src_offset = ta_get_byte_offset(&source_obj);
            let src_owner = ta_data_owner(&source_obj);
            let src_data = src_owner.borrow().get_binary_data().unwrap();
            let src_data = src_data.borrow();

            let data = owner.borrow().get_binary_data().unwrap();
            let mut data = data.borrow_mut();

            for i in 0..src_len {
                if target_offset + i >= length {
                    break;
                }
                let v = read_value(&src_data, src_offset + i * src_ty.element_size(), src_ty);
                write_value(
                    &mut data,
                    byte_offset + (target_offset + i) * element_size,
                    ty,
                    v,
                );
            }
        } else {
            // 配列風オブジェクトからコピー
            let src_len = source_obj.borrow().get("length").to_number() as usize;
            let owner = ta_data_owner(&object);
            let data = owner.borrow().get_binary_data().unwrap();
            let mut data = data.borrow_mut();

            for i in 0..src_len {
                if target_offset + i >= length {
                    break;
                }
                let v = source_obj.borrow().get_index(i).to_number();
                write_value(
                    &mut data,
                    byte_offset + (target_offset + i) * element_size,
                    ty,
                    v,
                );
            }
        }
    }

    Ok(JSValue::undefined())
}

fn ta_copy_within(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let object = ta_receiver(&args, "copyWithin")?;
    let ty = ta_get_type(&object)?;
    let element_size = ty.element_size();
    let length = object.borrow().get(TA_LENGTH).to_number() as usize;
    let byte_offset = ta_get_byte_offset(&object);

    let target = args.get(1).map(|v| v.to_number() as isize).unwrap_or(0);
    let start = args.get(2).map(|v| v.to_number() as isize).unwrap_or(0);
    let end = args
        .get(3)
        .map(|v| v.to_number() as isize)
        .unwrap_or(length as isize);

    let target = if target < 0 {
        (length as isize + target).max(0)
    } else {
        target.min(length as isize)
    } as usize;
    let start = if start < 0 {
        (length as isize + start).max(0)
    } else {
        start.min(length as isize)
    } as usize;
    let end = if end < 0 {
        (length as isize + end).max(0)
    } else {
        end.min(length as isize)
    } as usize;

    let count = (end.saturating_sub(start)).min(length.saturating_sub(target));

    let owner = ta_data_owner(&object);
    let data = owner.borrow().get_binary_data().unwrap();
    let mut data = data.borrow_mut();

    // 一時バッファにコピーしてから書き戻し（オーバーラップ対応）
    let mut temp = vec![0u8; count * element_size];
    for i in 0..count {
        let v = read_value(&data, byte_offset + (start + i) * element_size, ty);
        write_value(&mut temp, i * element_size, ty, v);
    }
    for i in 0..count {
        let v = read_value(&temp, i * element_size, ty);
        write_value(&mut data, byte_offset + (target + i) * element_size, ty, v);
    }

    Ok(JSValue::from_object(Rc::clone(&object)))
}

fn ta_fill(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let object = ta_receiver(&args, "fill")?;
    let ty = ta_get_type(&object)?;
    let element_size = ty.element_size();
    let length = object.borrow().get(TA_LENGTH).to_number() as usize;
    let byte_offset = ta_get_byte_offset(&object);

    let value = args
        .get(1)
        .cloned()
        .unwrap_or(JSValue::from_number(0.0))
        .to_number();
    let start = args.get(2).map(|v| v.to_number() as isize).unwrap_or(0);
    let end = args
        .get(3)
        .map(|v| v.to_number() as isize)
        .unwrap_or(length as isize);

    let start = if start < 0 {
        (length as isize + start).max(0)
    } else {
        start.min(length as isize)
    } as usize;
    let end = if end < 0 {
        (length as isize + end).max(0)
    } else {
        end.min(length as isize)
    } as usize;

    let owner = ta_data_owner(&object);
    let data = owner.borrow().get_binary_data().unwrap();
    let mut data = data.borrow_mut();

    for i in start..end {
        write_value(&mut data, byte_offset + i * element_size, ty, value);
    }

    Ok(JSValue::from_object(Rc::clone(&object)))
}

// ---- インストール ----

pub fn install(global: &Rc<RefCell<JSObject>>) {
    // %TypedArray% プロトタイプ（共有）
    let mut ta_proto = JSObject::new();

    // 各インデックスアクセサ（簡易実装: get/set はインデックス付きで）
    ta_proto.set(
        "subarray".to_string(),
        JSValue::from_native_function(ta_subarray),
    );
    ta_proto.set("set".to_string(), JSValue::from_native_function(ta_set));
    ta_proto.set(
        "copyWithin".to_string(),
        JSValue::from_native_function(ta_copy_within),
    );
    ta_proto.set("fill".to_string(), JSValue::from_native_function(ta_fill));

    // 各タイプのコンストラクタとプロトタイプをインストール
    for ty in ALL_TYPES {
        let type_str = ty.name();
        let element_size = ty.element_size();

        // プロトタイプ（%TypedArray%.prototype を継承）
        let mut proto = JSObject::with_prototype(Some(Rc::new(RefCell::new(ta_proto.clone()))));
        proto.set(
            TA_TYPE.to_string(),
            JSValue::from_str(match ty {
                TypedArrayType::Int8 => "Int8Array",
                TypedArrayType::Uint8 => "Uint8Array",
                TypedArrayType::Uint8Clamped => "Uint8ClampedArray",
                TypedArrayType::Int16 => "Int16Array",
                TypedArrayType::Uint16 => "Uint16Array",
                TypedArrayType::Int32 => "Int32Array",
                TypedArrayType::Uint32 => "Uint32Array",
                TypedArrayType::Float32 => "Float32Array",
                TypedArrayType::Float64 => "Float64Array",
                TypedArrayType::BigInt64 => "BigInt64Array",
                TypedArrayType::BigUint64 => "BigUint64Array",
            }),
        );
        proto.define_property(
            "BYTES_PER_ELEMENT".to_string(),
            Property::read_only(JSValue::from_number(element_size as f64)),
        );

        // インデックス getter/setter（簡易: "get" / "set" メソッドとして）
        proto.set(
            "__get__".to_string(),
            JSValue::from_native_function(ta_getter),
        );
        proto.set(
            "__set__".to_string(),
            JSValue::from_native_function(ta_setter),
        );

        // コンストラクタ
        let mut constructor = JSObject::new();
        constructor.set(
            TA_TYPE.to_string(),
            JSValue::from_str(match ty {
                TypedArrayType::Int8 => "Int8",
                TypedArrayType::Uint8 => "Uint8",
                TypedArrayType::Uint8Clamped => "Uint8Clamped",
                TypedArrayType::Int16 => "Int16",
                TypedArrayType::Uint16 => "Uint16",
                TypedArrayType::Int32 => "Int32",
                TypedArrayType::Uint32 => "Uint32",
                TypedArrayType::Float32 => "Float32",
                TypedArrayType::Float64 => "Float64",
                TypedArrayType::BigInt64 => "BigInt64",
                TypedArrayType::BigUint64 => "BigUint64",
            }),
        );
        constructor.set(
            "__construct__".to_string(),
            JSValue::from_native_function(typed_array_constructor),
        );
        constructor.set(
            "prototype".to_string(),
            JSValue::from_object(Rc::new(RefCell::new(proto))),
        );
        constructor.define_property(
            "BYTES_PER_ELEMENT".to_string(),
            Property::read_only(JSValue::from_number(element_size as f64)),
        );

        global.borrow_mut().set(
            type_str.to_string(),
            JSValue::from_object(Rc::new(RefCell::new(constructor))),
        );
    }
}
