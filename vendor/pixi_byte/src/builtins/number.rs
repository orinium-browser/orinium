//! Minimal Number constructor and prototype.

use std::cell::RefCell;
use std::rc::Rc;

use num_bigint::BigInt;
use num_traits::FromPrimitive;

use crate::error::{JSError, JSResult};
use crate::lexer::Span;
use crate::value::JSValue;
use crate::value::jsobject::{JSObject, Property};
use crate::value::jsvalue::JsValueKind;
use crate::vm::VM;

fn receiver(args: &[JSValue], method: &str) -> JSResult<f64> {
    match args.first() {
        Some(value) if value.kind() == JsValueKind::Number => Ok(value.as_number().unwrap()),
        _ => Err(JSError::TypeError(format!(
            "Number.prototype.{method}: invalid receiver"
        ))),
    }
}

fn number_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).cloned().unwrap_or(JSValue::from_number(0.0));
    Ok(JSValue::from_number(vm.to_number_value(value)?))
}

fn big_int_constructor(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let undefined = JSValue::undefined();
    let value = args.get(1).unwrap_or(&undefined);

    let integer = match value.kind() {
        JsValueKind::BigInt => value.as_bigint().unwrap().clone(),
        JsValueKind::Boolean => BigInt::from(u8::from(value.as_boolean().unwrap())),
        JsValueKind::Number => {
            let value = value.as_number().unwrap();

            if value.is_finite() && value.fract() == 0.0 {
                BigInt::from_f64(value).ok_or_else(|| {
                    JSError::RangeError("Cannot convert number to a BigInt".into())
                })?
            } else {
                return Err(JSError::RangeError(
                    "Cannot convert number to a BigInt".into(),
                ));
            }
        }
        JsValueKind::String => {
            let value = value.as_string().unwrap();

            value.trim().parse().map_err(|_| {
                JSError::SyntaxError(
                    format!("Cannot convert {value} to a BigInt"),
                    Span::new(0, 0, 0, 0),
                )
            })?
        }
        _ => {
            return Err(JSError::RangeError(
                "Cannot convert value to a BigInt".into(),
            ));
        }
    };

    Ok(JSValue::from_bigint(integer))
}

/// `BigInt.asIntN(bits, value)` and `BigInt.asUintN(bits, value)`.
///
/// `bits` is truncated to `ToIndex`; very large widths would allocate an
/// enormous modulus, so widths that cannot change a practical value return
/// the value's low bits directly (zero for the wrapper widths used on the web).
fn big_int_as_n(args: Vec<JSValue>, signed: bool) -> JSResult<JSValue> {
    const MAX_WIDTH: u64 = 4096;
    let bits_value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    if !bits_value.is_finite() || bits_value < 0.0 {
        return Err(JSError::RangeError(
            "BigInt.asIntN: bits must be a non-negative integer".into(),
        ));
    }
    let bits = bits_value.trunc() as u64;
    let value = args.get(2).cloned().unwrap_or_else(JSValue::undefined);
    let Some(integer) = value.as_bigint().cloned() else {
        return Err(JSError::TypeError(
            "BigInt.asIntN: value must be a BigInt".into(),
        ));
    };
    if bits == 0 {
        return Ok(JSValue::from_bigint(BigInt::from(0)));
    }
    if bits > MAX_WIDTH {
        return Ok(JSValue::from_bigint(integer));
    }
    let modulus = BigInt::from(1) << bits as u32;
    let mut result = integer % &modulus;
    if result.sign() == num_bigint::Sign::Minus {
        result += &modulus;
    }
    if signed {
        let half = &modulus >> 1u32;
        if result >= half {
            result -= &modulus;
        }
    }
    Ok(JSValue::from_bigint(result))
}

fn big_int_as_int_n(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    big_int_as_n(args, true)
}

fn big_int_as_uint_n(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    big_int_as_n(args, false)
}

/// Attaches the static methods that pages feature-detect on `BigInt`.
pub fn install_bigint_statics(vm: &mut VM) {
    let bigint = vm.global_object.borrow().get("BigInt");
    let Some(function_object) = vm.user_function_object(&bigint) else {
        return;
    };
    let mut function_object = function_object.borrow_mut();
    function_object.set(
        "asIntN".to_string(),
        JSValue::from_native_function(big_int_as_int_n),
    );
    function_object.set(
        "asUintN".to_string(),
        JSValue::from_native_function(big_int_as_uint_n),
    );
}

fn global_is_nan(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    Ok(JSValue::from_bool(value.is_nan()))
}

fn global_is_finite(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    Ok(JSValue::from_bool(value.is_finite()))
}

fn parse_int(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let input = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let mut input = input.trim_start();
    let negative = input.starts_with('-');
    if input.starts_with(['-', '+']) {
        input = &input[1..];
    }
    let requested_radix = args.get(2).map(JSValue::to_number).unwrap_or(0.0) as u32;
    let mut radix = requested_radix;
    if radix == 0 {
        radix = if input.starts_with("0x") || input.starts_with("0X") {
            16
        } else {
            10
        };
    }
    if !(2..=36).contains(&radix) {
        return Ok(JSValue::from_number(f64::NAN));
    }
    if radix == 16 && (input.starts_with("0x") || input.starts_with("0X")) {
        input = &input[2..];
    }
    let mut value = 0.0;
    let mut digits = 0;
    for character in input.chars() {
        let Some(digit) = character.to_digit(radix) else {
            break;
        };
        value = value * radix as f64 + digit as f64;
        digits += 1;
    }
    if digits == 0 {
        return Ok(JSValue::from_number(f64::NAN));
    }
    Ok(JSValue::from_number(if negative { -value } else { value }))
}

fn parse_float(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let input = args.get(1).map(JSValue::to_string).unwrap_or_default();
    let input = input.trim_start();
    if input.starts_with("Infinity") || input.starts_with("+Infinity") {
        return Ok(JSValue::from_number(f64::INFINITY));
    }
    if input.starts_with("-Infinity") {
        return Ok(JSValue::from_number(f64::NEG_INFINITY));
    }
    let mut parsed = None;
    for (end, _) in input.char_indices().skip(1) {
        if let Ok(value) = input[..end].parse::<f64>() {
            parsed = Some(value);
        }
    }
    if let Ok(value) = input.parse::<f64>() {
        parsed = Some(value);
    }
    Ok(JSValue::from_number(parsed.unwrap_or(f64::NAN)))
}

fn number_to_string(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = receiver(&args, "toString")?;
    let radix = match args.get(1) {
        None => 10,
        Some(val) if val.is_undefined() => 10,
        Some(val) => {
            let num = val.to_number();
            if num.is_nan() || num < 2.0 || num > 36.0 {
                return Err(JSError::RangeError(
                    "Number.toString radix must be between 2 and 36".to_string(),
                ));
            }
            num as u32
        }
    };
    if !(2..=36).contains(&radix) {
        return Err(JSError::RangeError(
            "Number.toString radix must be between 2 and 36".to_string(),
        ));
    }
    if radix == 10 || !value.is_finite() || value.fract() != 0.0 {
        return Ok(JSValue::from_string(
            JSValue::from_number(value).to_string(),
        ));
    }

    let negative = value.is_sign_negative();
    let mut integer = value.abs() as u64;
    let mut digits = Vec::new();
    loop {
        let digit = (integer % radix as u64) as u8;
        digits.push(if digit < 10 {
            (b'0' + digit) as char
        } else {
            (b'a' + digit - 10) as char
        });
        integer /= radix as u64;
        if integer == 0 {
            break;
        }
    }
    if negative {
        digits.push('-');
    }
    digits.reverse();
    Ok(JSValue::from_string(digits.into_iter().collect()))
}

fn number_value_of(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(JSValue::from_number(receiver(&args, "valueOf")?))
}

fn number_to_fixed(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = receiver(&args, "toFixed")?;
    let digits = args.get(1).map(JSValue::to_number).unwrap_or(0.0);
    if !(0.0..=100.0).contains(&digits) {
        return Err(JSError::RangeError(
            "toFixed() digits argument must be between 0 and 100".to_string(),
        ));
    }
    let digits = digits.trunc() as usize;
    if !value.is_finite() {
        return Ok(JSValue::from_string(
            JSValue::from_number(value).to_string(),
        ));
    }
    Ok(JSValue::from_string(format!("{value:.digits$}")))
}

fn number_to_exponential(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = receiver(&args, "toExponential")?;
    if !value.is_finite() {
        return Ok(JSValue::from_string(
            JSValue::from_number(value).to_string(),
        ));
    }
    let digits = args.get(1).map(JSValue::to_number);
    let raw = match digits {
        Some(digits) if digits.is_finite() => {
            if !(0.0..=100.0).contains(&digits) {
                return Err(JSError::RangeError(
                    "toExponential() argument must be between 0 and 100".to_string(),
                ));
            }
            format!("{value:.prec$e}", prec = digits.trunc() as usize)
        }
        _ => format!("{value:e}"),
    };
    Ok(JSValue::from_string(normalize_exponent(&raw)))
}

fn normalize_exponent(raw: &str) -> String {
    match raw.split_once('e') {
        Some((mantissa, exponent)) => match exponent.parse::<i32>() {
            Ok(exponent) => format!("{mantissa}e{exponent:+}"),
            Err(_) => raw.to_string(),
        },
        None => raw.to_string(),
    }
}

fn number_to_precision(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = receiver(&args, "toPrecision")?;
    let Some(precision) = args.get(1).map(JSValue::to_number) else {
        return Ok(JSValue::from_string(
            JSValue::from_number(value).to_string(),
        ));
    };
    if !value.is_finite() {
        return Ok(JSValue::from_string(
            JSValue::from_number(value).to_string(),
        ));
    }
    if !(1.0..=100.0).contains(&precision) {
        return Err(JSError::RangeError(
            "toPrecision() argument must be between 1 and 100".to_string(),
        ));
    }
    let precision = precision.trunc() as usize;
    if value == 0.0 {
        return Ok(JSValue::from_string(format!(
            "{value:.prec$}",
            prec = precision - 1
        )));
    }
    let exponent = value.abs().log10().floor() as i32;
    if exponent < -6 || exponent >= precision as i32 {
        let raw = format!("{value:.prec$e}", prec = precision - 1);
        Ok(JSValue::from_string(normalize_exponent(&raw)))
    } else {
        let decimals = (precision as i32 - 1 - exponent).max(0) as usize;
        Ok(JSValue::from_string(format!("{value:.decimals$}")))
    }
}

fn number_is_integer(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    Ok(JSValue::from_bool(
        value.is_finite() && value.fract() == 0.0,
    ))
}

fn number_is_safe_integer(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    Ok(JSValue::from_bool(
        value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0,
    ))
}

fn number_is_finite(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    Ok(JSValue::from_bool(value.is_finite()))
}

fn number_is_nan(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).map(JSValue::to_number).unwrap_or(f64::NAN);
    Ok(JSValue::from_bool(value.is_nan()))
}

/// Installs Number and its primitive prototype.
pub fn install(global: &Rc<RefCell<JSObject>>) {
    {
        let mut global = global.borrow_mut();
        global.set(
            "isNaN".to_string(),
            JSValue::from_native_function(global_is_nan),
        );
        global.set(
            "isFinite".to_string(),
            JSValue::from_native_function(global_is_finite),
        );
        global.set(
            "parseInt".to_string(),
            JSValue::from_native_function(parse_int),
        );
        global.set(
            "parseFloat".to_string(),
            JSValue::from_native_function(parse_float),
        );
        global.set(
            "BigInt".to_string(),
            JSValue::from_native_function(big_int_constructor),
        );
        global.define_property(
            "Infinity".to_string(),
            Property::read_only(JSValue::from_number(f64::INFINITY)),
        );
        global.define_property(
            "NaN".to_string(),
            Property::read_only(JSValue::from_number(f64::NAN)),
        );
    }

    let mut prototype = JSObject::new();
    prototype.set(
        "toString".to_string(),
        JSValue::from_native_function(number_to_string),
    );
    prototype.set(
        "valueOf".to_string(),
        JSValue::from_native_function(number_value_of),
    );
    prototype.set(
        "toFixed".to_string(),
        JSValue::from_native_function(number_to_fixed),
    );
    prototype.set(
        "toExponential".to_string(),
        JSValue::from_native_function(number_to_exponential),
    );
    prototype.set(
        "toPrecision".to_string(),
        JSValue::from_native_function(number_to_precision),
    );
    prototype.set(
        "toLocaleString".to_string(),
        JSValue::from_native_function(number_to_string),
    );

    let mut constructor = JSObject::new();
    constructor.set(
        "__construct__".into(),
        JSValue::from_native_function(number_constructor),
    );
    constructor.set(
        "__call__".to_string(),
        JSValue::from_native_function(number_constructor),
    );
    constructor.set(
        "prototype".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(prototype))),
    );
    constructor.set(
        "parseInt".to_string(),
        JSValue::from_native_function(parse_int),
    );
    constructor.set(
        "parseFloat".to_string(),
        JSValue::from_native_function(parse_float),
    );
    constructor.set(
        "isInteger".to_string(),
        JSValue::from_native_function(number_is_integer),
    );
    constructor.set(
        "isSafeInteger".to_string(),
        JSValue::from_native_function(number_is_safe_integer),
    );
    constructor.set(
        "isFinite".to_string(),
        JSValue::from_native_function(number_is_finite),
    );
    constructor.set(
        "isNaN".to_string(),
        JSValue::from_native_function(number_is_nan),
    );
    constructor.define_property(
        "MAX_SAFE_INTEGER".to_string(),
        Property::read_only(JSValue::from_number(9_007_199_254_740_991.0)),
    );
    constructor.define_property(
        "MIN_SAFE_INTEGER".to_string(),
        Property::read_only(JSValue::from_number(-9_007_199_254_740_991.0)),
    );
    constructor.define_property(
        "MAX_VALUE".to_string(),
        Property::read_only(JSValue::from_number(f64::MAX)),
    );
    constructor.define_property(
        "MIN_VALUE".to_string(),
        Property::read_only(JSValue::from_number(f64::MIN_POSITIVE)),
    );
    constructor.define_property(
        "EPSILON".to_string(),
        Property::read_only(JSValue::from_number(f64::EPSILON)),
    );
    constructor.define_property(
        "POSITIVE_INFINITY".to_string(),
        Property::read_only(JSValue::from_number(f64::INFINITY)),
    );
    constructor.define_property(
        "NEGATIVE_INFINITY".to_string(),
        Property::read_only(JSValue::from_number(f64::NEG_INFINITY)),
    );
    constructor.define_property(
        "NaN".to_string(),
        Property::read_only(JSValue::from_number(f64::NAN)),
    );
    global.borrow_mut().set(
        "Number".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(constructor))),
    );
}
