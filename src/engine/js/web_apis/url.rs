use pixi_byte::value::JSArray;
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;
use url::quirks;

const URL_HREF: &str = "__orinium_url_href";
const SEARCH_PARAMS_DATA: &str = "__orinium_search_params_data";

pub(crate) fn install_url_apis(engine: &mut pixi_byte::JSEngine) {
    let mut url_constructor_object = JSObject::new();
    url_constructor_object.set(
        "__construct__".to_string(),
        JSValue::from_native_function(url_constructor),
    );
    let mut prototype = JSObject::with_prototype(Some(Rc::clone(&engine.vm().object_prototype)));
    for name in ["toString", "toJSON"] {
        prototype.set(name.into(), JSValue::from_native_function(url_to_string));
    }
    url_constructor_object.set(
        "createObjectURL".to_string(),
        JSValue::from_native_function(create_object_url),
    );
    url_constructor_object.set(
        "revokeObjectURL".to_string(),
        JSValue::from_native_function(revoke_object_url),
    );
    url_constructor_object.define_property(
        "prototype".into(),
        Property::read_only(JSValue::from_object(Rc::new(RefCell::new(prototype)))),
    );
    let mut params_constructor_object = JSObject::new();
    params_constructor_object.set(
        "__construct__".to_string(),
        JSValue::from_native_function(url_search_params_constructor),
    );
    params_constructor_object.define_property(
        "prototype".into(),
        Property::read_only(JSValue::from_object(Rc::new(RefCell::new(
            search_params_prototype(engine.vm()),
        )))),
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

/// `URL.createObjectURL(blob)` — registers the blob and returns a `blob:` URL
/// carrying the document's origin.
fn create_object_url(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let Some((data, mime)) = args.get(1).and_then(super::file::blob_snapshot) else {
        return Err(JSError::TypeError(
            "URL.createObjectURL: argument must be a Blob".to_string(),
        ));
    };
    let origin = crate::engine::js::common::runtime_origin(vm)
        .unwrap_or_else(|| "null".to_string());
    let url = super::blob_url::create_blob_url(&origin, data, mime);
    Ok(JSValue::from_string(url))
}

/// `URL.revokeObjectURL(url)` — drops the blob URL entry. Malformed or
/// unknown URLs are ignored.
fn revoke_object_url(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    if let Some(value) = args.get(1) {
        super::blob_url::revoke_blob_url(&value.to_string());
    }
    Ok(JSValue::undefined())
}

fn url_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let input = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let parsed = url::Url::parse(&input).or_else(|_| {
        let base = args.get(2).unwrap_or(&JSValue::undefined()).to_string();
        url::Url::parse(&base)?.join(&input)
    });
    let parsed = parsed.map_err(|_| JSError::TypeError("Invalid URL".to_string()))?;
    Ok(JSValue::from_object(make_url_object(vm, parsed)))
}

fn make_url_object(vm: &VM, url: url::Url) -> Rc<RefCell<JSObject>> {
    let mut object = crate::engine::js::common::interface_object(vm, "URL");
    // Keep the serialized URL with the live parameter list. This avoids a
    // reference cycle while letting either API update the same URL.
    let params = make_url_search_params(vm, url.query().unwrap_or(""));
    params
        .borrow_mut()
        .set(URL_HREF.into(), JSValue::from_string(url.to_string()));
    object.define_property(
        "href".into(),
        super::dom::element::accessor_property(url_to_string, set_url_href),
    );
    object.define_property(
        "origin".into(),
        crate::engine::js::common::read_only_accessor_property(|_, args| {
            Ok(JSValue::from_string(quirks::origin(&current_url(&args)?)))
        }),
    );
    // PixiByte native accessors are function pointers. Bind each pair of
    // getters and setters to the same serialized URL without capturing it.
    macro_rules! component {
        ($get:ident, $set:ident) => {
            object.define_property(
                stringify!($get).into(),
                super::dom::element::accessor_property(
                    |_, args| {
                        Ok(JSValue::from_string(
                            quirks::$get(&current_url(&args)?).into(),
                        ))
                    },
                    |_, args| {
                        let mut url = current_url(&args)?;
                        let value = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
                        // Invalid component assignments leave the URL unchanged.
                        let _ = quirks::$set(&mut url, &value);
                        store_url(&args, url, stringify!($get) == "search")
                    },
                ),
            );
        };
    }
    component!(protocol, set_protocol);
    component!(username, set_username);
    component!(password, set_password);
    component!(host, set_host);
    component!(hostname, set_hostname);
    component!(port, set_port);
    component!(pathname, set_pathname);
    component!(search, set_search);
    component!(hash, set_hash);
    object.define_property(
        "searchParams".to_string(),
        Property::read_only(JSValue::from_object(params)),
    );
    Rc::new(RefCell::new(object))
}

fn url_params(args: &[JSValue]) -> JSResult<Rc<RefCell<JSObject>>> {
    args.first()
        .and_then(JSValue::as_object)
        .and_then(|url| url.borrow().get("searchParams").as_object())
        .filter(|params| params.borrow().get(URL_HREF).is_string())
        .ok_or_else(|| JSError::TypeError("URL method called on incompatible receiver".into()))
}

fn url_to_string(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(url_params(&args)?.borrow().get(URL_HREF))
}

fn linked_url(params: &Rc<RefCell<JSObject>>) -> Option<url::Url> {
    let href = params.borrow().get(URL_HREF);
    url::Url::parse(href.as_string()?).ok()
}

fn current_url(args: &[JSValue]) -> JSResult<url::Url> {
    linked_url(&url_params(args)?).ok_or_else(|| JSError::TypeError("Invalid URL".into()))
}

fn set_url_href(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let value = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let url = url::Url::parse(&value).map_err(|_| JSError::TypeError("Invalid URL".into()))?;
    store_url(&args, url, true)
}

fn store_url(args: &[JSValue], url: url::Url, refresh_query: bool) -> JSResult<JSValue> {
    let params = url_params(args)?;
    if refresh_query {
        // Update the existing searchParams object without re-encoding the query.
        store_pairs(&params, url.query_pairs().into_owned().collect());
    }
    params
        .borrow_mut()
        .set(URL_HREF.into(), JSValue::from_string(url.to_string()));
    Ok(JSValue::undefined())
}

fn url_search_params_constructor(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let input = args
        .get(1)
        .filter(|value| !value.is_undefined())
        .map(JSValue::to_string)
        .unwrap_or_default();
    Ok(JSValue::from_object(make_url_search_params(
        vm,
        input.strip_prefix('?').unwrap_or(&input),
    )))
}

fn make_url_search_params(vm: &VM, source: &str) -> Rc<RefCell<JSObject>> {
    let object = Rc::new(RefCell::new(crate::engine::js::common::interface_object(
        vm,
        "URLSearchParams",
    )));
    let pairs = url::form_urlencoded::parse(source.as_bytes())
        .into_owned()
        .collect();
    store_pairs(&object, pairs);
    object
}

fn search_params_prototype(vm: &VM) -> JSObject {
    let mut object = JSObject::with_prototype(Some(Rc::clone(&vm.object_prototype)));
    let entries = JSValue::from_native_function(search_params_entries);
    object.set("entries".into(), entries.clone());
    object.set("@@iterator".into(), entries);
    object.set(
        "keys".into(),
        JSValue::from_native_function(search_params_keys),
    );
    object.set(
        "values".into(),
        JSValue::from_native_function(search_params_values),
    );
    object.set(
        "forEach".into(),
        JSValue::from_native_function(search_params_for_each),
    );
    object.set(
        "get".to_string(),
        JSValue::from_native_function(search_params_get),
    );
    object.set(
        "getAll".into(),
        JSValue::from_native_function(search_params_get_all),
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
    object
}

fn search_params_receiver(args: &[JSValue]) -> JSResult<Rc<RefCell<JSObject>>> {
    let Some(params) = args.first().and_then(JSValue::as_object) else {
        return Err(JSError::TypeError(
            "URLSearchParams method called on incompatible receiver".to_string(),
        ));
    };
    if !params.borrow().get(SEARCH_PARAMS_DATA).is_object() {
        return Err(JSError::TypeError(
            "URLSearchParams method called on incompatible receiver".to_string(),
        ));
    }
    Ok(Rc::clone(&params))
}

// Keep decoded keys and values adjacent. Each next() reads the current list
// in constant time, including after append, set or delete replaced the data.
fn pair_at(params: &Rc<RefCell<JSObject>>, index: usize) -> Option<(JSValue, JSValue)> {
    let data = params.borrow().get(SEARCH_PARAMS_DATA).as_object()?;
    let data = data.borrow();
    let offset = index.checked_mul(2)?;
    let key = data.get_index(offset);
    if key.is_undefined() {
        return None;
    }
    Some((key, data.get_index(offset + 1)))
}

fn search_params_pairs(params: &Rc<RefCell<JSObject>>) -> Vec<(String, String)> {
    (0..)
        .map_while(|i| pair_at(params, i))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn set_search_params_pairs(params: &Rc<RefCell<JSObject>>, pairs: Vec<(String, String)>) {
    if let Some(mut url) = linked_url(params) {
        let query = serialize_pairs(&pairs);
        url.set_query((!query.is_empty()).then_some(&query));
        params
            .borrow_mut()
            .set(URL_HREF.into(), JSValue::from_string(url.to_string()));
    }
    store_pairs(params, pairs);
}

fn store_pairs(params: &Rc<RefCell<JSObject>>, pairs: Vec<(String, String)>) {
    let data = pairs
        .into_iter()
        .flat_map(|(k, v)| [JSValue::from_string(k), JSValue::from_string(v)])
        .collect();
    params.borrow_mut().set(
        SEARCH_PARAMS_DATA.into(),
        JSArray::from_vec(data).to_object(),
    );
}

fn search_params_entries(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    search_params_iterator(&args, "entries")
}

fn search_params_keys(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    search_params_iterator(&args, "keys")
}

fn search_params_values(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    search_params_iterator(&args, "values")
}

fn search_params_iterator(args: &[JSValue], kind: &str) -> JSResult<JSValue> {
    let params = search_params_receiver(args)?;
    let mut iter = JSObject::new();
    iter.set("params".into(), JSValue::from_object(params));
    iter.set("kind".into(), JSValue::from_string(kind.into()));
    iter.set("index".into(), JSValue::from_number(0.0));
    iter.set(
        "next".into(),
        JSValue::from_native_function(search_params_next),
    );
    iter.set(
        "@@iterator".into(),
        JSValue::from_native_function(|_, args| {
            Ok(args.first().cloned().unwrap_or(JSValue::undefined()))
        }),
    );
    Ok(JSValue::from_object(Rc::new(RefCell::new(iter))))
}

fn search_params_next(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let iter = args
        .first()
        .and_then(JSValue::as_object)
        .ok_or_else(|| JSError::TypeError("Invalid URLSearchParams iterator".into()))?;
    let index = iter.borrow().get("index").to_number() as usize;
    let params = iter.borrow().get("params").as_object();
    let pair = params.and_then(|params| pair_at(&params, index));
    let mut result = JSObject::new();
    result.set("done".into(), JSValue::from_bool(pair.is_none()));
    let value = if let Some((key, value)) = pair {
        iter.borrow_mut()
            .set("index".into(), JSValue::from_number(index as f64 + 1.0));
        match iter.borrow().get("kind").as_string() {
            Some("keys") => key,
            Some("values") => value,
            _ => vm.array_from_values(vec![key, value]),
        }
    } else {
        iter.borrow_mut().set("params".into(), JSValue::undefined());
        JSValue::undefined()
    };
    result.set("value".into(), value);
    Ok(JSValue::from_object(Rc::new(RefCell::new(result))))
}

fn search_params_for_each(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let callback = args
        .get(1)
        .filter(|v| v.is_callable())
        .ok_or_else(|| JSError::TypeError("Expected a callback".into()))?;
    let this = args.get(2).cloned().unwrap_or(JSValue::undefined());
    let mut index = 0;
    while let Some((key, value)) = pair_at(&params, index) {
        vm.call(
            callback.clone(),
            this.clone(),
            vec![value, key, args[0].clone()],
        )?;
        index += 1;
    }
    Ok(JSValue::undefined())
}

fn search_params_get(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    Ok(search_params_pairs(&params)
        .into_iter()
        .find_map(|(key, value)| (key == name).then_some(JSValue::from_string(value)))
        .unwrap_or(JSValue::null()))
}

fn search_params_get_all(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args
        .get(1)
        .ok_or_else(|| JSError::TypeError("URLSearchParams.getAll requires a name".into()))?
        .to_string();
    let matches = (0..)
        .map_while(|i| pair_at(&params, i))
        .filter_map(|(key, value)| (key.as_string() == Some(name.as_str())).then_some(value))
        .collect();
    Ok(vm.array_from_values(matches))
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
    let mut replacement = Some(value);
    pairs.retain_mut(|(key, current)| {
        if key != &name {
            return true;
        }
        let Some(value) = replacement.take() else {
            return false;
        };
        *current = value;
        true
    });
    if let Some(value) = replacement {
        pairs.push((name, value));
    }
    set_search_params_pairs(&params, pairs);
    Ok(JSValue::undefined())
}

fn search_params_append(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let value = args.get(2).unwrap_or(&JSValue::undefined()).to_string();
    let mut pairs = search_params_pairs(&params);
    pairs.push((name, value));
    set_search_params_pairs(&params, pairs);
    Ok(JSValue::undefined())
}

fn search_params_delete(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    let name = args.get(1).unwrap_or(&JSValue::undefined()).to_string();
    let mut pairs = search_params_pairs(&params);
    pairs.retain(|(key, _)| key != &name);
    set_search_params_pairs(&params, pairs);
    Ok(JSValue::undefined())
}

fn search_params_to_string(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    let params = search_params_receiver(&args)?;
    Ok(JSValue::from_string(serialize_pairs(&search_params_pairs(
        &params,
    ))))
}

fn serialize_pairs(pairs: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(pairs.iter().map(|(key, value)| (key, value)));
    serializer.finish()
}
