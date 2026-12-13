use pixi_byte::JSEngine;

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
