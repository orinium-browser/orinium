//! Intl.Segmenter using Unicode's default boundaries. Language-specific
//! dictionary segmentation is not yet available.
use super::console::{canonicalize_locale, make_intl_constructor};
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

const GRANULARITY: &str = "__segmenter_granularity";
const LOCALE: &str = "__segmenter_locale";

pub(super) fn constructor() -> JSValue {
    make_intl_constructor(
        construct,
        &[("segment", segment), ("resolvedOptions", resolved_options)],
    )
}

fn construct(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = args
        .first()
        .and_then(JSValue::as_object)
        .ok_or_else(|| JSError::TypeError("Intl.Segmenter requires new".into()))?;
    let locale = args
        .get(1)
        .and_then(|value| {
            value
                .as_string_owned()
                .or_else(|| value.as_object()?.borrow().get("0").as_string_owned())
        })
        .unwrap_or_else(|| "en-US".into());
    let granularity = args
        .get(2)
        .and_then(JSValue::as_object)
        .map(|options| options.borrow().get("granularity"))
        .filter(|value| !value.is_undefined())
        .map(|value| value.to_string())
        .unwrap_or_else(|| "grapheme".into());
    if !matches!(granularity.as_str(), "grapheme" | "word" | "sentence") {
        return Err(JSError::RangeError("Invalid segmenter granularity".into()));
    }
    let mut receiver = receiver.borrow_mut();
    receiver.define_property(
        LOCALE.into(),
        Property::read_only(JSValue::from_string(canonicalize_locale(&locale))),
    );
    receiver.define_property(
        GRANULARITY.into(),
        Property::read_only(JSValue::from_string(granularity)),
    );
    Ok(JSValue::undefined())
}

fn segmenter(args: &[JSValue]) -> JSResult<Rc<RefCell<JSObject>>> {
    args.first()
        .and_then(JSValue::as_object)
        .filter(|obj| obj.borrow().has_own_property(GRANULARITY))
        .ok_or_else(|| JSError::TypeError("Invalid Intl.Segmenter receiver".into()))
}

fn resolved_options(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let receiver = segmenter(&args)?;
    let mut options = JSObject::new();
    options.set("locale".into(), receiver.borrow().get(LOCALE));
    options.set("granularity".into(), receiver.borrow().get(GRANULARITY));
    Ok(JSValue::from_object(Rc::new(RefCell::new(options))))
}

fn segment(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let granularity = segmenter(&args)?.borrow().get(GRANULARITY).to_string();
    let text = args
        .get(1)
        .cloned()
        .unwrap_or(JSValue::undefined())
        .to_string();
    let input = JSValue::from_string(text);
    let text = input.as_string().unwrap_or_default();
    let parts: Box<dyn Iterator<Item = &str> + '_> = match granularity.as_str() {
        "word" => Box::new(text.split_word_bounds()),
        "sentence" => Box::new(text.split_sentence_bounds()),
        _ => Box::new(text.graphemes(true)),
    };
    // JS string offsets count UTF-16 code units, not scalar values or bytes.
    let mut index = 0;
    let mut records = Vec::new();
    for part in parts {
        let mut record = JSObject::new();
        record.set("segment".into(), JSValue::from_string(part.to_owned()));
        record.set("index".into(), JSValue::from_number(index as f64));
        record.set("input".into(), input.clone());
        if granularity == "word" {
            record.set(
                "isWordLike".into(),
                JSValue::from_bool(part.unicode_words().next().is_some()),
            );
        }
        records.push(JSValue::from_object(Rc::new(RefCell::new(record))));
        index += part.encode_utf16().count();
    }
    let segments = vm.array_from_values(records);
    if let Some(array) = segments.as_object() {
        array.borrow_mut().set(
            "containing".into(),
            JSValue::from_native_function(containing),
        );
    }
    Ok(segments)
}

fn containing(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(array) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError("Invalid Segments receiver".into()));
    };
    let offset = args.get(1).map(JSValue::to_number).unwrap_or(0.0).trunc();
    if offset < 0.0 {
        return Ok(JSValue::undefined());
    }
    let offset = offset as usize;
    let array = array.borrow();
    let mut low = 0usize;
    let mut high = array.get("length").to_number() as usize;
    while low < high {
        let mid = low + (high - low) / 2;
        let value = array.get(&mid.to_string());
        let Some(item) = value.as_object() else { break };
        let item = item.borrow();
        let start = item.get("index").to_number() as usize;
        if offset < start {
            high = mid;
        } else if offset - start
            < item
                .get("segment")
                .as_string()
                .unwrap_or_default()
                .encode_utf16()
                .count()
        {
            return Ok(value);
        } else {
            low = mid + 1;
        }
    }
    Ok(JSValue::undefined())
}
