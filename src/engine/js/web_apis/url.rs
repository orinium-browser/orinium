use pixi_byte::value::JSArray;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

const URL_HREF: &str = "__orinium_url_href";
const SEARCH_PARAMS_DATA: &str = "__orinium_search_params_data";

pub(crate) fn install_url_apis(engine: &mut pixi_byte::JSEngine) {
    let url_prototype = Rc::new(RefCell::new(make_url_prototype()));
    let mut url_constructor_object = JSObject::new();
    url_constructor_object.set(
        "__construct__".to_string(),
        JSValue::from_native_function(url_constructor),
    );
    url_constructor_object.set(
        "prototype".to_string(),
        JSValue::from_object(Rc::clone(&url_prototype)),
    );
    let params_prototype = Rc::new(RefCell::new(make_url_search_params_prototype()));
    let mut params_constructor_object = JSObject::new();
    params_constructor_object.set(
        "__construct__".to_string(),
        JSValue::from_native_function(url_search_params_constructor),
    );
    params_constructor_object.set(
        "prototype".to_string(),
        JSValue::from_object(Rc::clone(&params_prototype)),
    );
    let mut global = engine.global_mut().borrow_mut();
    global.set(
        "URL".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(url_constructor_object))),
    );
    global.set(
        "URLSearchParams".to_string(),
        JSValue::from_object(Rc::new(RefCell::new(params_constructor_object))),
    );
}

fn make_url_prototype() -> JSObject {
    let mut object = JSObject::new();
    object.set(
        "toString".to_string(),
        JSValue::from_native_function(url_to_string),
    );
    object.set(
        "toJSON".to_string(),
        JSValue::from_native_function(url_to_string),
    );
    object
}

fn make_url_search_params_prototype() -> JSObject {
    let mut object = JSObject::new();
    for (name, func) in [
        (
            "get",
            search_params_get as fn(&mut VM, Vec<JSValue>) -> JSResult<JSValue>,
        ),
        ("has", search_params_has),
        ("set", search_params_set),
        ("append", search_params_append),
        ("delete", search_params_delete),
        ("toString", search_params_to_string),
        ("keys", search_params_keys),
        ("values", search_params_values),
        ("entries", search_params_entries),
        ("forEach", search_params_for_each),
    ] {
        object.set(name.to_string(), JSValue::from_native_function(func));
    }
    object
}

fn url_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let input = args
        .get(1)
        .map(|value| url_argument(vm, value))
        .unwrap_or_default();
    let base = args
        .get(2)
        .map(|value| url_argument(vm, value))
        .unwrap_or_default();
    let parsed = url::Url::parse(&input).or_else(|_| url::Url::parse(&base)?.join(&input));
    let parsed = parsed.map_err(|_| {
        log::info!("URL: invalid input {input:?} with base {base:?}");
        JSError::TypeError("Invalid URL".to_string())
    })?;
    Ok(JSValue::from_object(make_url_object(parsed)))
}

/// Converts a constructor argument to a URL string.
///
/// A `URL` object carries its value in `__orinium_url_href`; Rust's generic
/// object-to-string would otherwise produce `[object Object]`.
fn url_argument(vm: &mut VM, value: &JSValue) -> String {
    if let Some(object) = value.as_object() {
        let href_getter = {
            let object = object.borrow();
            if let Some(href) = object.get(URL_HREF).as_string() {
                return href.to_string();
            }
            // `new URL(".", location)` reads the Location `href` accessor.
            object
                .get_property_descriptor("href")
                .and_then(|property| property.getter)
        };
        if let Some(getter) = href_getter
            && let Ok(href) = vm.call(getter, value.clone(), Vec::new())
            && let Some(href) = href.as_string()
        {
            return href.to_string();
        }
    }
    value.to_string()
}

fn make_url_object(url: url::Url) -> Rc<RefCell<JSObject>> {
    let mut object = JSObject::new();
    object.set(URL_HREF.to_string(), JSValue::from_string(url.to_string()));
    for (name, value) in [
        ("href", url.to_string()),
        ("origin", url.origin().ascii_serialization()),
        ("protocol", format!("{}:", url.scheme())),
        (
            "host",
            url.host_str()
                .map(|host| {
                    url.port()
                        .map_or_else(|| host.to_string(), |port| format!("{host}:{port}"))
                })
                .unwrap_or_default(),
        ),
        ("hostname", url.host_str().unwrap_or("").to_string()),
        (
            "port",
            url.port().map(|port| port.to_string()).unwrap_or_default(),
        ),
        ("pathname", url.path().to_string()),
        (
            "search",
            url.query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default(),
        ),
        (
            "hash",
            url.fragment()
                .map(|fragment| format!("#{fragment}"))
                .unwrap_or_default(),
        ),
    ] {
        object.define_property(
            name.to_string(),
            Property::read_only(JSValue::from_string(value)),
        );
    }
    object.define_property(
        "searchParams".to_string(),
        Property::read_only(JSValue::from_object(make_url_search_params(
            url.query().unwrap_or(""),
        ))),
    );
    object.set(
        "toString".to_string(),
        JSValue::from_native_function(url_to_string),
    );
    object.set(
        "toJSON".to_string(),
        JSValue::from_native_function(url_to_string),
    );
    Rc::new(RefCell::new(object))
}

fn url_to_string(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some(url) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "URL method called on incompatible receiver".to_string(),
        ));
    };
    Ok(url.borrow().get(URL_HREF))
}

fn url_search_params_constructor(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let input = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    Ok(JSValue::from_object(make_url_search_params(
        input.strip_prefix('?').unwrap_or(&input),
    )))
}

fn make_url_search_params(source: &str) -> Rc<RefCell<JSObject>> {
    make_url_search_params_with_prototype(source, None)
}

fn make_url_search_params_with_prototype(
    source: &str,
    prototype: Option<Rc<RefCell<JSObject>>>,
) -> Rc<RefCell<JSObject>> {
    let mut object = match prototype {
        Some(proto) => JSObject::with_prototype(Some(proto)),
        None => JSObject::new(),
    };
    object.set(
        SEARCH_PARAMS_DATA.to_string(),
        JSValue::from_string(source.to_string()),
    );
    object.set(
        "get".to_string(),
        JSValue::from_native_function(search_params_get),
    );
    object.set(
        "has".to_string(),
        JSValue::from_native_function(search_params_has),
    );
    object.set(
        "set".to_string(),
        JSValue::from_native_function(search_params_set),
    );
    object.set(
        "append".to_string(),
        JSValue::from_native_function(search_params_append),
    );
    object.set(
        "delete".to_string(),
        JSValue::from_native_function(search_params_delete),
    );
    object.set(
        "toString".to_string(),
        JSValue::from_native_function(search_params_to_string),
    );
    object.set(
        "keys".to_string(),
        JSValue::from_native_function(search_params_keys),
    );
    object.set(
        "values".to_string(),
        JSValue::from_native_function(search_params_values),
    );
    object.set(
        "entries".to_string(),
        JSValue::from_native_function(search_params_entries),
    );
    object.set(
        "forEach".to_string(),
        JSValue::from_native_function(search_params_for_each),
    );
    Rc::new(RefCell::new(object))
}

fn search_params_receiver(args: &[JSValue]) -> JSResult<Rc<RefCell<JSObject>>> {
    let Some(params) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "URLSearchParams method called on incompatible receiver".to_string(),
        ));
    };
    if !params.borrow().get(SEARCH_PARAMS_DATA).is_string() {
        return Err(JSError::TypeError(
            "URLSearchParams method called on incompatible receiver".to_string(),
        ));
    }
    Ok(Rc::clone(&params))
}

fn search_params_pairs(params: &Rc<RefCell<JSObject>>) -> Vec<(String, String)> {
    let Some(source) = params.borrow().get(SEARCH_PARAMS_DATA).as_string_owned() else {
        return Vec::new();
    };
    url::form_urlencoded::parse(source.as_bytes())
        .into_owned()
        .collect()
}

fn set_search_params_pairs(params: &Rc<RefCell<JSObject>>, pairs: &[(String, String)]) {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(pairs.iter().map(|(key, value)| (key, value)));
    params.borrow_mut().set(
        SEARCH_PARAMS_DATA.to_string(),
        JSValue::from_string(serializer.finish()),
    );
}

fn search_params_get(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    Ok(search_params_pairs(&params)
        .into_iter()
        .find_map(|(key, value)| (key == name).then_some(JSValue::from_string(value)))
        .unwrap_or(JSValue::null()))
}

fn search_params_has(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    Ok(JSValue::from_bool(
        search_params_pairs(&params)
            .into_iter()
            .any(|(key, _)| key == name),
    ))
}

fn search_params_set(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let value = args.get(2).unwrap_or(&JSValue::undefined()).to_string();
    let mut pairs = search_params_pairs(&params);
    pairs.retain(|(key, _)| key != &name);
    pairs.push((name, value));
    set_search_params_pairs(&params, &pairs);
    Ok(JSValue::undefined())
}

fn search_params_append(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let value = args.get(2).unwrap_or(&JSValue::undefined()).to_string();
    let mut pairs = search_params_pairs(&params);
    pairs.push((name, value));
    set_search_params_pairs(&params, &pairs);
    Ok(JSValue::undefined())
}

fn search_params_delete(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let mut pairs = search_params_pairs(&params);
    pairs.retain(|(key, _)| key != &name);
    set_search_params_pairs(&params, &pairs);
    Ok(JSValue::undefined())
}

fn search_params_to_string(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    Ok(params.borrow().get(SEARCH_PARAMS_DATA))
}

fn search_params_keys(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let values = search_params_pairs(&params)
        .into_iter()
        .map(|(key, _)| JSValue::from_string(key))
        .collect::<Vec<_>>();
    Ok(JSArray::from_vec(values).to_object())
}

fn search_params_values(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let values = search_params_pairs(&params)
        .into_iter()
        .map(|(_, value)| JSValue::from_string(value))
        .collect::<Vec<_>>();
    Ok(JSArray::from_vec(values).to_object())
}

fn search_params_entries(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let values = search_params_pairs(&params)
        .into_iter()
        .map(|(key, value)| {
            JSArray::from_vec(vec![JSValue::from_string(key), JSValue::from_string(value)])
                .to_object()
        })
        .collect::<Vec<_>>();
    Ok(JSArray::from_vec(values).to_object())
}

fn search_params_for_each(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let callback = args.get(1).cloned().unwrap_or_else(JSValue::undefined);
    let this_arg = args.get(2).cloned().unwrap_or_else(JSValue::undefined);
    let pairs = search_params_pairs(&params);
    for (key, value) in pairs {
        vm.call(
            callback.clone(),
            this_arg.clone(),
            vec![JSValue::from_string(value), JSValue::from_string(key)],
        )?;
    }
    Ok(JSValue::undefined())
}
