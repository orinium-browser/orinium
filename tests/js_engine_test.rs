use pixi_byte::JSEngine;

#[test]
fn class_code_rejects_failed_property_writes() {
    let mut engine = JSEngine::new();
    let value = engine
        .eval(
            r#"
        let locked = Object.preventExtensions({});
        locked.x = 1;
        let count = 0;
        try { class A { [locked.x = 2]() {} } } catch(e) { if(e instanceof TypeError) count++; }
        class B { run() { locked["x"] = 3; } }
        try { new B().run(); } catch(e) { if(e instanceof TypeError) count++; }
        count
    "#,
        )
        .unwrap();
    assert_eq!(value.to_string(), "2");
}

#[test]
fn super_uses_method_kind_and_current_receiver() {
    let mut engine = JSEngine::new();
    let value = engine
        .eval(
            r#"
        class A {
            static get x() { return this.n; }
            static f() { return this.n + 1; }
            get x() { return this.n + 2; }
        }
        class B extends A {
            static read() { return super.x + super["f"](); }
            read() { return super.x; }
        }
        B.n = 3;
        let b = new B(); b.n = 10;
        B.read() + b.read()
    "#,
        )
        .unwrap();
    assert_eq!(value.to_string(), "19");
}

#[test]
fn class_members_replace_configurable_function_properties() {
    let mut engine = JSEngine::new();
    let value = engine
        .eval(
            r#"
        class C { static name() { return 7; } get x() { return 4; } set x(v) {} }
        const d = Object.getOwnPropertyDescriptor(C.prototype, "x");
        [C.name(), Object.keys(C).length, d.enumerable, typeof d.get, typeof d.set].join(",")
    "#,
        )
        .unwrap();
    assert_eq!(value.to_string(), "7,0,false,function,function");
}

#[test]
fn callable_instances_use_the_function_prototype() {
    let mut engine = JSEngine::new();
    let value = engine.eval(r#"
        class Action extends Function {}
        [(new Action()) instanceof Function, (() => 0) instanceof Function, 3 instanceof Function].join(',')
    "#).unwrap();
    assert_eq!(value.to_string(), "true,true,false");
}

#[test]
fn new_resolves_constructor_before_argument_expressions() {
    let mut engine = JSEngine::new();
    let value = engine
        .eval(
            r#"
        let ran = false, missing, first, second;
        try { new Unbound(ran = true); } catch(e) { first = e.name; }
        try { new missing(); } catch(e) { second = e.name; }
        [first, ran, second].join(',')
    "#,
        )
        .unwrap();
    assert_eq!(value.to_string(), "ReferenceError,false,TypeError");
}

#[test]
fn derived_construction_binds_super_result_and_checks_this() {
    let mut engine = JSEngine::new();
    let value = engine.eval(r#"
        class Base { constructor(a) { return {a}; } }
        class Derived extends Base {
          constructor() {
            let before;
            try { this.x = 1; } catch (e) { before = e.name; }
            super(4);
            this.before = before;
            try { super(5); } catch (e) { this.after = e.name; }
          }
        }
        const d = new Derived();
        const errors = [];
        try { Base(); } catch(e) { errors.push(e.name); }
        try { new (class extends Base { constructor(){ return undefined; } })(); } catch(e) { errors.push(e.name); }
        [d.a,d.before,d.after,errors.join('/')].join(',')
    "#).unwrap();
    assert_eq!(
        value.to_string(),
        "4,ReferenceError,ReferenceError,TypeError/ReferenceError"
    );
}

#[test]
fn class_heritage_preserves_callable_identity_and_null_prototypes() {
    let mut engine = JSEngine::new();
    let value = engine.eval(r#"
        class Parent {}
        class Child extends Parent {}
        class Bare extends null {}
        let invalid;
        try { class Bad extends (() => 1) {} } catch(e) { invalid = e.name; }
        [Object.getPrototypeOf(Child) === Parent, Object.getPrototypeOf(Child.prototype) === Parent.prototype,
         Object.getPrototypeOf(Bare) === Function.prototype, Object.getPrototypeOf(Bare.prototype) === null, invalid].join(',')
    "#).unwrap();
    assert_eq!(value.to_string(), "true,true,true,true,TypeError");
}

#[test]
fn construct_reads_bound_new_target_prototype_before_call() {
    let mut engine = JSEngine::new();
    let value = engine
        .eval(
            r#"
        let order = '';
        function Target() { order += 'call'; }
        let Bound = Target.bind(null);
        Object.defineProperty(Bound, 'prototype', {get() { order += 'get'; throw 42; }});
        try { Reflect.construct(Target, [], Bound); } catch (e) { order += e; }
        order
    "#,
        )
        .unwrap();
    assert_eq!(value.to_string(), "get42");
}

#[test]
fn direct_eval_shares_parameter_bindings_but_respects_shadowing() {
    let mut engine = JSEngine::new();
    let value = engine
        .eval(
            r#"
        var x = "outer";
        function probe(a = () => x, ...[b = eval('var x = "inner"')]) { return a(); }
        function local(eval) { return eval('hi'); }
        [probe(), x, local(s => s), eval(12)].join(',')
    "#,
        )
        .unwrap();
    assert_eq!(value.to_string(), "inner,outer,hi,12");
}

#[test]
fn native_and_script_errors_expose_their_constructor() {
    let mut engine = JSEngine::new();
    let result = engine.eval(r#"
        let ok = false;
        try { new Array(-1); } catch (e) { ok = e.constructor === RangeError; }
        ok && new ReferenceError().constructor === ReferenceError && new Error().constructor === Error
    "#).unwrap();
    assert_eq!(result.to_string(), "true");
}

#[test]
fn empty_derived_constructor_compiles_without_a_super_call() {
    let mut engine = JSEngine::new();
    engine
        .eval("class Base {} class Child extends Base { field = 42; constructor() {} }")
        .unwrap();
    assert_eq!(engine.eval("typeof Child").unwrap().to_string(), "function");
    let result = engine
        .eval("let error; try { new Child(); } catch (e) { error = e.name; } error")
        .unwrap();
    assert_eq!(result.to_string(), "ReferenceError");
}

#[test]
fn rest_parameters_handle_missing_positional_arguments() {
    let mut engine = JSEngine::new();
    let result = engine.eval(
        "const rest = (a, b, ...tail) => tail; [rest().length, rest(1).length, rest(1,2,3)[0]].join(',')",
    ).unwrap();
    assert_eq!(result.to_string(), "0,0,3");
}

#[test]
fn array_creation_and_map_validate_lengths_and_preserve_holes() {
    let mut engine = JSEngine::new();
    let result = engine
        .eval(
            r#"
        const a = new Array(3);
        a[1] = 42;
        const b = a.map(x => x + 1);
        [b.length, 0 in b, b[1], 2 in b, new Array(4294967295).length].join(',');
    "#,
        )
        .unwrap();
    assert_eq!(result.to_string(), "3,false,43,false,4294967295");
    for source in [
        "new Array(4294967296)",
        "new Array(1e100)",
        "Array.prototype.map.call({length: 'Infinity'}, x => x)",
    ] {
        assert!(
            matches!(engine.eval(source), Err(pixi_byte::JSError::RangeError(_))),
            "{source}"
        );
    }
}

#[test]
fn splice_moves_sparse_properties_near_the_safe_integer_limit() {
    let mut engine = JSEngine::new();
    let result = engine.eval(r#"
        const obj = {length: Infinity, "9007199254740990": "last"};
        Array.prototype.splice.call(obj);
        const oldLength = obj.length;
        const deleted = Array.prototype.splice.call(obj, -2, 1);
        [oldLength, 0 in deleted, obj.length, obj["9007199254740989"], "9007199254740990" in obj].join(',');
    "#).unwrap();
    assert_eq!(
        result.to_string(),
        "9007199254740991,false,9007199254740990,last,false"
    );
    assert!(matches!(
        engine.eval("Array.prototype.splice.call({length: Infinity}, 0, 0, 1)"),
        Err(pixi_byte::JSError::TypeError(_))
    ));
}

#[test]
fn excessive_typed_array_storage_throws_range_error() {
    let mut engine = JSEngine::new();
    for source in [
        "new BigInt64Array({length: 9007199254740992})",
        "new BigUint64Array(1e100)",
    ] {
        assert!(
            matches!(engine.eval(source), Err(pixi_byte::JSError::RangeError(_))),
            "{source}"
        );
    }
}
