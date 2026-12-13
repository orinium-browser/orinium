//! Bytecode Virtual Machine (VM)
//!
//! シンプルなスタックベースのバイトコードインタープリタです。
//! - スタック (Vec<JSValue>) を使用
//! - 関数呼び出し時はスタック/環境を切り替える

pub mod inst;
pub mod optimize;

use crate::compiler::{BytecodeChunk, Opcode};
use crate::error::{JSError, JSResult};
use crate::intern::{FunctionParam, NameId};
use crate::runtime::{CallFrame, Environment, FunctionName};
use crate::value::jsobject::{JSObject, Property};
use crate::value::jsvalue::{
    ArrowFunctionData, FunctionData, JSValue, JsValueKind, NATIVE_CALLABLE_ID_BIT,
};
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

struct Job {
    callback: JSValue,
    this: JSValue,
    arguments: Vec<JSValue>,
}

/// Bytecode opcodes executed by this process (diagnostics).
pub(crate) static EXECUTED_OPCODES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Callable-object cache size, mirrored for diagnostics outside the VM.
pub(crate) static LIVE_CALLABLE_OBJECTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Jobs dropped because the queue or a drain was full (diagnostics).
pub(crate) static DROPPED_JOBS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Smallest callable-object cache size that triggers a reclamation sweep.
const CALLABLE_OBJECT_SWEEP_FLOOR: usize = 1024;

/// Whether a cached callable object is unreachable garbage.
///
/// `identity` is the value's [`callable_storage_identity`], where the high bits
/// mark bound functions.
///
/// [`callable_storage_identity`]: JSValue::callable_storage_identity
fn callable_object_is_garbage(identity: u64, object: &Rc<RefCell<JSObject>>) -> bool {
    // Native function objects are shared per function pointer; different boxed
    // instances of the same native function may still be reachable through
    // different call paths. They are bounded by the binary, so never collect
    // them.
    if identity & NATIVE_CALLABLE_ID_BIT != 0 {
        return false;
    }
    // Any other holder means JS code can still reach the object.
    if Rc::strong_count(object) > 1 {
        return false;
    }
    if std::env::var_os("PIXI_SWEEP_AGGRESSIVE").is_some() {
        return true;
    }
    let object = object.borrow();
    let Some(value) = object.own_property_value("__call__") else {
        return false;
    };
    let mut internal_refs = object.reference_count_in_properties(&value);
    // The engine-created prototype holds `constructor`, another reference to the
    // same value. It may only be treated as engine-internal while nothing else
    // holds it: otherwise JS could still reach the function through
    // `fn.prototype.constructor` even though it dropped `fn` itself.
    if let Some(prototype_value) = object.own_property_value("prototype") {
        // `var p = fn.prototype` keeps sharing the property's boxed value, so the
        // count stays at 2 (property + local clone) only while nothing outside
        // this entry holds the prototype.
        if prototype_value.boxed_strong_count() > 2 {
            return false;
        }
        if let Some(prototype) = prototype_value.as_object() {
            // One holder is the `prototype` property itself, the other is the
            // clone above. Anything else is JS code.
            if Rc::strong_count(&prototype) > 2 {
                return false;
            }
            internal_refs += prototype.borrow().reference_count_in_properties(&value);
        }
    }
    // `value` is a local clone, so the count is exactly `1 + internal_refs`
    // when no reference outside this entry's object graph exists.
    value.boxed_strong_count() == internal_refs + 1
}

/// The environment a closure value captures, if any.
fn captured_environment(value: &JSValue) -> Option<Rc<RefCell<Environment>>> {
    match value.kind() {
        JsValueKind::Function => value.as_function().and_then(|func| func.env.clone()),
        JsValueKind::ArrowFunction => value.as_arrow_function().and_then(|func| func.env.clone()),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum ArithmeticOp {
    Sub,
    Mul,
    Div,
    Mod,
    Power,
}

#[derive(Clone, Copy)]
enum BitwiseOp {
    And,
    Or,
    Xor,
    LeftShift,
    RightShift,
}

#[derive(Clone, Copy)]
enum PrimitiveHint {
    Default,
    Number,
    String,
}

impl PrimitiveHint {
    fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Number => "number",
            Self::String => "string",
        }
    }
}

/// Bookkeeping sizes owned by the VM.
///
/// Exposed so memory-regression tests can distinguish "the engine still holds
/// N entries" from "the allocator has not returned pages yet": a leak that is
/// rooted in VM state shows up here before it shows up in process RSS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VmDiagnostics {
    /// Materialized callable objects still cached by the VM.
    pub callable_objects: usize,
    /// Host jobs waiting at the next microtask checkpoint.
    pub pending_jobs: usize,
    /// Call frames currently on the JS stack.
    pub frames: usize,
    /// Values currently on the operand stack.
    pub stack: usize,
}

/// 仮想マシン
pub struct VM {
    /// オペランドスタック
    pub(crate) stack: Vec<JSValue>,
    /// コールフレーム
    pub frames: Vec<CallFrame>,
    /// グローバルオブジェクト（非モジュールスクリプトの `this` などに利用）
    pub global_object: Rc<RefCell<crate::value::jsobject::JSObject>>,
    /// Function.prototype への参照（関数値のプロパティ検索に利用）
    pub function_prototype: Rc<RefCell<JSObject>>,
    /// Object.prototype used by ordinary and host-created objects.
    pub object_prototype: Rc<RefCell<JSObject>>,
    /// String.prototype への参照（文字列プリミティブのメソッド検索に利用）
    pub string_prototype: Rc<RefCell<JSObject>>,
    /// Number.prototype への参照（数値プリミティブのメソッド検索に利用）
    pub number_prototype: Rc<RefCell<JSObject>>,
    /// Own properties for user-defined callable values, keyed by function identity.
    callable_object_cache: HashMap<u64, Rc<RefCell<JSObject>>>,
    /// Cache size that triggers the next [`VM::reclaim_dead_callable_objects`]
    /// sweep. Reclamation is amortised: the sweep runs once the cache doubles
    /// past the live set it left behind (or reaches the floor).
    callable_object_sweep_at: usize,
    /// Bytecode position (pc) of the most recent terminal error, if any.
    pub(crate) last_error_pc: Option<usize>,
    /// pc of the currently-executing opcode.
    pub(crate) current_pc: usize,
    /// Name of the innermost function where the terminal error originated.
    pub(crate) last_error_fn: Option<String>,
    /// Function-name call stack (innermost first) at the terminal error.
    pub(crate) last_error_stack: Vec<String>,
    /// Locals captured at the terminal error, innermost scope first.
    pub(crate) last_error_variables: Vec<(String, String)>,
    /// Number of real arguments passed to the native function currently
    /// running (excluding the receiver that the call path prepends).
    ///
    /// Builtins that model methods which ignore `this` (the `Object` statics)
    /// use it to tell the synthetic receiver apart from real arguments, even
    /// when the receiver and the first argument are the same value.
    pub(crate) native_arg_count: Option<usize>,
    /// Host data slot.
    ///
    /// A shared slot where the host (the embedding app) can store arbitrary state.
    /// Native functions are plain function pointers (`fn(&mut VM, Vec<JSValue>)`)
    /// and cannot capture closures, so host state (e.g. the DOM tree) is accessed
    /// from native functions through this slot via `downcast_ref`.
    pub host: Option<Rc<RefCell<dyn Any>>>,
    /// 現在の [[Construct]] 操作における newTarget。
    /// ネイティブコンストラクタから `vm.current_new_target()` で読み取る。
    construct_new_target: JSValue,
    jobs: VecDeque<Job>,
}

enum ControlFlow {
    Continue,
    Jump(usize),
    Return(JSValue),
    PushTry {
        catch_target: Option<usize>,
        finally_target: Option<usize>,
    },
    PopTry,
    BeginFinally,
    EndFinally,
}

struct TryHandler {
    catch_target: Option<usize>,
    finally_target: Option<usize>,
    env: Rc<RefCell<Environment>>,
}

enum PendingFinally {
    Normal,
    Throw(JSError),
    Return(JSValue),
}

impl VM {
    /// 新しい VM インスタンスを作成します。
    pub fn new() -> Self {
        // グローバルオブジェクトを作成し、グローバル環境を初期化
        let global_obj = crate::value::jsobject::JSObject::new();
        let global_rc = Rc::new(RefCell::new(global_obj));
        // builtins を初期化してグローバルに組み込みを登録
        let function_prototype = crate::builtins::Builtins::new().init(&global_rc);
        global_rc.borrow_mut().set(
            "eval".into(),
            JSValue::from_native_function(Self::indirect_eval),
        );
        let object_constructor = global_rc.borrow().get("Object");
        let object_prototype = if let Some(constructor) = object_constructor.as_object() {
            constructor
                .borrow()
                .get("prototype")
                .as_object()
                .unwrap_or_else(|| Rc::new(RefCell::new(JSObject::new())))
        } else {
            Rc::new(RefCell::new(JSObject::new()))
        };
        let string_constructor = global_rc.borrow().get("String");
        let string_prototype = if let Some(constructor) = string_constructor.as_object() {
            constructor
                .borrow()
                .get("prototype")
                .as_object()
                .unwrap_or_else(|| Rc::new(RefCell::new(JSObject::new())))
        } else {
            Rc::new(RefCell::new(JSObject::new()))
        };
        let number_constructor = global_rc.borrow().get("Number");
        let number_prototype = if let Some(constructor) = number_constructor.as_object() {
            constructor
                .borrow()
                .get("prototype")
                .as_object()
                .unwrap_or_else(|| Rc::new(RefCell::new(JSObject::new())))
        } else {
            Rc::new(RefCell::new(JSObject::new()))
        };

        let global_frame = CallFrame::new(
            Environment::new(),
            JSValue::from_object(global_rc.clone()),
            JSValue::undefined(),
            None,
        );

        let mut vm = Self {
            stack: Vec::new(),
            frames: vec![global_frame],
            global_object: global_rc,
            function_prototype,
            object_prototype,
            last_error_pc: None,
            current_pc: 0,
            last_error_fn: None,
            last_error_stack: Vec::new(),
            last_error_variables: Vec::new(),
            string_prototype,
            number_prototype,
            callable_object_cache: HashMap::new(),
            callable_object_sweep_at: CALLABLE_OBJECT_SWEEP_FLOOR,
            native_arg_count: None,
            host: None,
            construct_new_target: JSValue::undefined(),
            jobs: VecDeque::new(),
        };
        crate::builtins::number::install_bigint_statics(&mut vm);
        // `import.meta` must be readable before any host script runs.
        vm.set_import_meta_url("about:blank");
        vm
    }

    /// Global object that backs the `import.meta` expression.
    pub const IMPORT_META_GLOBAL: &str = "__pixi_import_meta";

    /// Points `import.meta.url` at `url` for the script about to be evaluated.
    ///
    /// The object identity is stable, so code that captured `import.meta` keeps
    /// seeing the URL of the script that is running now.
    pub fn set_import_meta_url(&mut self, url: &str) {
        let url_value = JSValue::from_string(url.to_string());
        let existing = self.global_object.borrow().get(Self::IMPORT_META_GLOBAL);
        if let Some(object) = existing.as_object() {
            object.borrow_mut().set("url".to_string(), url_value);
            return;
        }
        let mut object = JSObject::with_prototype(Some(Rc::clone(&self.object_prototype)));
        object.set("url".to_string(), url_value);
        self.global_object.borrow_mut().set(
            Self::IMPORT_META_GLOBAL.to_string(),
            JSValue::from_object(Rc::new(RefCell::new(object))),
        );
    }

    /// Enqueues a callable job for the next host microtask checkpoint.
    pub fn enqueue_job(&mut self, callback: JSValue, this: JSValue, arguments: Vec<JSValue>) {
        const MAX_JOBS_QUEUE: usize = 1000;
        if self.jobs.len() >= MAX_JOBS_QUEUE {
            DROPPED_JOBS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        self.jobs.push_back(Job {
            callback,
            this,
            arguments,
        });
    }

    /// Returns whether any asynchronous jobs are still waiting to run.
    pub fn has_pending_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Total bytecode opcodes executed by this process (diagnostics).
    pub fn executed_opcodes() -> u64 {
        EXECUTED_OPCODES.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Snapshot of the engine's bookkeeping sizes (memory diagnostics).
    pub fn diagnostics(&self) -> VmDiagnostics {
        VmDiagnostics {
            callable_objects: self.callable_object_cache.len(),
            pending_jobs: self.jobs.len(),
            frames: self.frames.len(),
            stack: self.stack.len(),
        }
    }

    /// Creates an Array object connected to the realm's `Array.prototype`.
    pub fn array_from_values(&self, values: Vec<JSValue>) -> JSValue {
        let array = crate::value::JSArray::from_vec(values).to_object();
        let Some(array_object) = array.as_object() else {
            unreachable!("JSArray must produce an object");
        };
        if let Some(constructor) = self.global_object.borrow().get("Array").as_object()
            && let Some(prototype) = constructor.borrow().get("prototype").as_object()
        {
            array_object.borrow_mut().set_prototype(Some(prototype));
        }
        array
    }

    /// `function@pc` of the innermost frame, for memory attribution.
    pub(crate) fn attribution_site(&self) -> String {
        let name = self
            .frames
            .last()
            .and_then(|frame| frame.function_name.as_ref())
            .map(|name| name.as_str())
            .unwrap_or_else(|| "<top>".to_string());
        format!("{name}@{}", self.current_pc)
    }

    pub(crate) fn user_function_object(
        &mut self,
        value: &JSValue,
    ) -> Option<Rc<RefCell<JSObject>>> {
        let identity = value.callable_storage_identity()?;
        if let Some(obj) = self.callable_object_cache.get(&identity) {
            return Some(Rc::clone(obj));
        }
        if self.callable_object_cache.len() >= self.callable_object_sweep_at {
            self.reclaim_dead_callable_objects();
        }

        let (constructible, length, name) = match value.kind() {
            JsValueKind::Function => {
                let func = value.as_function().unwrap();
                let intern = func.chunk.intern.borrow();
                let name = func.name.map(|id| intern.name(id).to_string());
                let length = func.params.len();
                (true, length, name)
            }
            JsValueKind::ArrowFunction => {
                let arrow = value.as_arrow_function().unwrap();
                let length = arrow.params.len();
                (false, length, None)
            }
            JsValueKind::NativeFunction => (false, 0, None),
            JsValueKind::BoundFunction => {
                let bound = value.as_bound_function().unwrap();
                let target_obj = self.user_function_object(&bound.target);
                let target_len = target_obj
                    .as_ref()
                    .and_then(|obj| obj.borrow().get("length").as_number())
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let target_name = target_obj
                    .as_ref()
                    .and_then(|obj| obj.borrow().get("name").as_string().map(|s| s.to_string()))
                    .unwrap_or_default();
                let bound_len = target_len.saturating_sub(bound.bound_args.len());
                let bound_name = if target_name.is_empty() {
                    "bound".to_string()
                } else {
                    format!("bound {target_name}")
                };
                // Bound functions inherit constructibility, but have no own
                // prototype until one is explicitly defined.
                (false, bound_len, Some(bound_name))
            }
            _ => return None,
        };

        if crate::census::attribution_enabled() {
            let site = self.attribution_site();
            crate::census::note("materialize", &site);
        }
        // Materialize lazily.
        let property_capacity = if constructible { 4 } else { 3 };
        let mut properties = JSObject::with_prototype_capacity(
            Some(Rc::clone(&self.function_prototype)),
            property_capacity,
        );
        properties.define_property(
            "__call__".to_string(),
            Property {
                value: value.clone(),
                enumerable: false,
                writable: false,
                configurable: false,
                getter: None,
                setter: None,
            },
        );
        properties.define_property(
            "length".to_string(),
            Property {
                value: JSValue::from_number(length as f64),
                enumerable: false,
                writable: false,
                configurable: true,
                getter: None,
                setter: None,
            },
        );
        properties.define_property(
            "name".to_string(),
            Property {
                value: JSValue::from_string(name.unwrap_or_default()),
                enumerable: false,
                writable: false,
                configurable: true,
                getter: None,
                setter: None,
            },
        );
        if constructible {
            let mut prototype =
                JSObject::with_prototype_capacity(Some(Rc::clone(&self.object_prototype)), 1);
            prototype.set("constructor".to_string(), value.clone());
            properties.define_property(
                "prototype".to_string(),
                Property {
                    value: JSValue::from_object(Rc::new(RefCell::new(prototype))),
                    enumerable: false,
                    writable: true,
                    configurable: false,
                    getter: None,
                    setter: None,
                },
            );
        }
        let obj = Rc::new(RefCell::new(properties));
        self.callable_object_cache.insert(identity, Rc::clone(&obj));
        LIVE_CALLABLE_OBJECTS.store(
            self.callable_object_cache.len(),
            std::sync::atomic::Ordering::Relaxed,
        );
        Some(obj)
    }

    /// Drops callable objects that nothing but this cache still references.
    ///
    /// A materialized function object exists so that own properties written to
    /// a function value survive across reads. It references its function value
    /// through `__call__` and `prototype.constructor`, while this cache holds
    /// the object: an `Rc` cycle that outlives the function on its own. The
    /// sweep breaks it for entries whose object has no other holder and whose
    /// function value is referenced only from inside the entry, which is the
    /// case once JS code drops its last reference to the function.
    fn reclaim_dead_callable_objects(&mut self) {
        self.callable_object_cache
            .retain(|identity, object| !callable_object_is_garbage(*identity, object));
        self.callable_object_sweep_at =
            (self.callable_object_cache.len() * 2).max(CALLABLE_OBJECT_SWEEP_FLOOR);
        LIVE_CALLABLE_OBJECTS.store(
            self.callable_object_cache.len(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub(crate) fn ensure_callable_object(
        &mut self,
        value: &JSValue,
    ) -> Option<Rc<RefCell<JSObject>>> {
        self.user_function_object(value)
    }

    /// References to `value` that a cached callable object of `identity` holds.
    ///
    /// `Ok(0)` when the value has no cached object. `Err(())` when that object
    /// is reachable from outside the cache (a live `Rc` holder), because then
    /// the entry is not garbage and neither are the references it makes.
    fn cached_object_refs_to(&self, identity: u64, value: &JSValue) -> Result<usize, ()> {
        let Some(object) = self.callable_object_cache.get(&identity) else {
            return Ok(0);
        };
        if Rc::strong_count(object) > 1 {
            return Err(());
        }
        let object = object.borrow();
        let mut refs = object.reference_count_in_properties(value);
        if let Some(prototype_value) = object.own_property_value("prototype") {
            // `var p = fn.prototype` clones the property's value, which keeps
            // sharing one boxed value: the count stays at 2 (the property and
            // the clone below) only while nothing outside holds it.
            if prototype_value.boxed_strong_count() > 2 {
                return Err(());
            }
            if let Some(prototype) = prototype_value.as_object() {
                // One holder is the property itself, the other the clone above.
                if Rc::strong_count(&prototype) > 2 {
                    return Err(());
                }
                refs += prototype.borrow().reference_count_in_properties(value);
            }
        }
        Ok(refs)
    }

    /// Breaks the `scope -> closure -> scope` reference cycle a finished scope
    /// leaves behind.
    ///
    /// A closure created in a scope captures that scope's environment, and the
    /// environment's bindings hold the closure (`var f = function () { ... }`,
    /// a named function expression, an argument default, ...). `Rc` cannot free
    /// such a cycle, so without this every function call that creates a closure
    /// would retain its whole scope forever -- which is what made long-running
    /// bundles grow without bound.
    ///
    /// The scope is only cleared when every closure it holds is referenced
    /// exclusively from that same cycle (its bindings plus its own callable
    /// object). Any other holder means JS can still reach the closure -- and
    /// therefore the scope -- so the scope is left untouched and the ordinary
    /// `Rc` counting decides its lifetime.
    fn reclaim_exited_scope(&mut self, env: &Rc<RefCell<Environment>>) {
        // A scope nothing else references is freed by `Rc` alone; the cycle
        // case is the only one that needs help.
        if Rc::strong_count(env) <= 1 {
            return;
        }
        let values = env.borrow().values();
        if values.is_empty() {
            return;
        }

        // Distinct closures that capture this scope, with their slot count.
        let mut captured: Vec<(JSValue, usize)> = Vec::new();
        for value in &values {
            let Some(captured_env) = captured_environment(value) else {
                continue;
            };
            if !Rc::ptr_eq(&captured_env, env) {
                continue;
            }
            match captured
                .iter_mut()
                .find(|(existing, _)| existing.same_reference(value))
            {
                Some((_, slots)) => *slots += 1,
                None => captured.push((value.clone(), 1)),
            }
        }
        if captured.is_empty() {
            // The scope is held by something that is not a closure created in
            // it (a nested scope, an escaping object, ...). Leave it alone.
            return;
        }
        if Rc::strong_count(env) != 1 + captured.len() {
            return;
        }

        let mut release_cache_entries = Vec::new();
        for (value, slots) in &captured {
            let cache_refs = match value.callable_storage_identity() {
                Some(identity) => match self.cached_object_refs_to(identity, value) {
                    Ok(refs) => {
                        if self.callable_object_cache.contains_key(&identity) {
                            release_cache_entries.push(identity);
                        }
                        refs
                    }
                    // The callable object is held from outside the cache, so
                    // the entry (and this closure) is still reachable.
                    Err(()) => return,
                },
                None => 0,
            };
            // Live clones held by this function: `slots` of them in the
            // `values` snapshot, plus one in `captured`; `slots` more are the
            // scope's own bindings.
            let accounted = 2 * slots + 1 + cache_refs;
            if value.boxed_strong_count() != accounted {
                return;
            }
        }

        for identity in release_cache_entries {
            self.callable_object_cache.remove(&identity);
        }
        LIVE_CALLABLE_OBJECTS.store(
            self.callable_object_cache.len(),
            std::sync::atomic::Ordering::Relaxed,
        );
        env.borrow().clear_bindings();
        if crate::census::attribution_enabled() {
            let site = self.attribution_site();
            crate::census::note("reclaimed-scope", &site);
        }
    }

    /// Runs queued jobs in FIFO order until the queue is empty.
    pub fn run_jobs(&mut self) -> JSResult<()> {
        const MAX_JOBS: usize = 500;
        let mut count = 0;
        while count < MAX_JOBS {
            let Some(job) = self.jobs.pop_front() else {
                break;
            };
            count += 1;
            self.call(job.callback, job.this, job.arguments)?;
        }
        Ok(())
    }

    /// Callable-object cache size (diagnostics).
    pub fn cached_callable_objects() -> usize {
        LIVE_CALLABLE_OBJECTS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Microtask jobs dropped because a queue or drain was full (diagnostics).
    pub fn dropped_jobs() -> u64 {
        DROPPED_JOBS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Bytecode position of the last terminal error (if any).
    pub fn last_error_pc(&self) -> Option<usize> {
        self.last_error_pc
    }

    /// Name of the innermost function where the last terminal error originated.
    pub fn last_error_fn(&self) -> Option<&str> {
        self.last_error_fn.as_deref()
    }

    /// Function-name call stack (innermost first) at the terminal error.
    pub fn last_error_stack(&self) -> &[String] {
        &self.last_error_stack
    }

    /// Local variables captured at the most recent terminal error.
    pub fn last_error_variables(&self) -> &[(String, String)] {
        &self.last_error_variables
    }

    pub fn execute(
        &mut self,
        chunk: &BytecodeChunk,
        resume_pc: Option<usize>,
    ) -> JSResult<JSValue> {
        self.last_error_pc = None;
        self.last_error_fn = None;
        self.last_error_stack.clear();
        self.last_error_variables.clear();
        // resume_pc が Some の場合はそのプログラムカウンタから、None の場合は先頭から実行する。
        let mut pc = resume_pc.unwrap_or(0);
        // 最適化済み命令列はチャンクがキャッシュしているので、変換と最適化は
        // チャンクごとに 1 度しか走らない。
        let vm_code: &[Opcode] = chunk.optimized_code();
        let mut handlers = Vec::new();
        let mut pending_finally = Vec::new();
        // プロパティキー文字列のスクラッチバッファ。文字列キー（定数プール由来）は
        // as_string() で借用できるため、ループ内で毎回 String を確保せずに済む。
        let mut key_scratch = String::new();
        // 診断用の環境変数はプロセスで 1 度だけ読む（`getenv` と String 確保を
        // `execute` ごとに払わない）。
        static DIAGNOSTICS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
        let (census_every, opcode_limit) = *DIAGNOSTICS.get_or_init(|| {
            let read = |name: &str| {
                std::env::var(name)
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0)
            };
            (read("PIXI_CENSUS_EVERY"), read("PIXI_OPCODE_LIMIT"))
        });
        let trace_opcodes = census_every != 0 || opcode_limit != 0;

        while pc < vm_code.len() {
            let opcode = &vm_code[pc];
            pc += 1;
            self.current_pc = pc - 1;
            if trace_opcodes {
                let total = EXECUTED_OPCODES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if opcode_limit != 0 && total > opcode_limit {
                    return Err(JSError::InternalError(format!(
                        "opcode limit {opcode_limit} reached (diagnostic)"
                    )));
                }
                if census_every != 0 && total.is_multiple_of(census_every) {
                    eprintln!(
                        "[census] opcodes={total} pc={} callables={} jobs={} frames={} stack={} | {}",
                        pc,
                        self.callable_object_cache.len(),
                        self.jobs.len(),
                        self.frames.len(),
                        self.stack.len(),
                        crate::census::report()
                    );
                }
            }

            let exec_result = self.execute_opcode(opcode, chunk, &mut key_scratch);
            let control = match exec_result {
                Ok(control) => control,
                Err(error) => {
                    pending_finally.pop();
                    if let Err(terminal) =
                        self.redirect_exception(error, &mut handlers, &mut pending_finally, &mut pc)
                    {
                        if self.last_error_pc.is_none() {
                            if std::env::var_os("PIXI_ERR_DUMP").is_some() {
                                crate::vm::dump_code_window(chunk, vm_code, pc.saturating_sub(1));
                            }
                            self.last_error_pc = Some(pc);
                            // Record the function name of the innermost frame
                            // (the actual origin of the error).
                            self.last_error_fn = self
                                .frames
                                .last()
                                .and_then(|f| f.function_name.as_ref().map(|n| n.as_str()));
                            self.last_error_stack = self
                                .frames
                                .iter()
                                .rev()
                                .take(24)
                                .map(|f| {
                                    f.function_name
                                        .as_ref()
                                        .map(FunctionName::as_str)
                                        .unwrap_or_else(|| "<anon>".to_string())
                                })
                                .collect();
                            self.last_error_variables.clear();
                            let intern = chunk.intern.borrow();
                            let mut seen = std::collections::HashSet::new();
                            for frame in self.frames.iter().rev() {
                                let mut environment = Some(Rc::clone(&frame.env));
                                while let Some(env) = environment {
                                    let borrowed = env.borrow();
                                    for (name_id, value) in borrowed.bindings_snapshot() {
                                        if seen.insert(name_id) {
                                            self.last_error_variables.push((
                                                intern.name(name_id).to_string(),
                                                value.to_console_string(),
                                            ));
                                        }
                                    }
                                    environment = borrowed.outer();
                                }
                            }
                        }
                        return Err(terminal);
                    }
                    continue;
                }
            };
            match control {
                ControlFlow::Continue => {}

                ControlFlow::Jump(target) => {
                    pc = target;
                }

                ControlFlow::Return(value) => {
                    pending_finally.pop();
                    if let Some(value) =
                        self.redirect_return(value, &mut handlers, &mut pending_finally, &mut pc)
                    {
                        return Ok(value);
                    }
                }
                ControlFlow::PushTry {
                    catch_target,
                    finally_target,
                } => handlers.push(TryHandler {
                    catch_target,
                    finally_target,
                    env: self.current_env(),
                }),
                ControlFlow::PopTry => {
                    handlers.pop();
                }
                ControlFlow::BeginFinally => pending_finally.push(PendingFinally::Normal),
                ControlFlow::EndFinally => match pending_finally.pop() {
                    Some(PendingFinally::Throw(error)) => {
                        self.redirect_exception(
                            error,
                            &mut handlers,
                            &mut pending_finally,
                            &mut pc,
                        )?;
                    }
                    Some(PendingFinally::Return(value)) => {
                        if let Some(value) = self.redirect_return(
                            value,
                            &mut handlers,
                            &mut pending_finally,
                            &mut pc,
                        ) {
                            return Ok(value);
                        }
                    }
                    Some(PendingFinally::Normal) | None => {}
                },
            }
        }

        Ok(self.stack.pop().unwrap_or(JSValue::undefined()))
    }

    fn redirect_exception(
        &mut self,
        error: JSError,
        handlers: &mut Vec<TryHandler>,
        pending_finally: &mut Vec<PendingFinally>,
        pc: &mut usize,
    ) -> JSResult<()> {
        let Some(handler) = handlers.pop() else {
            return Err(error);
        };
        self.current_frame_mut().env = handler.env;
        if let Some(catch_target) = handler.catch_target {
            let value = match error {
                JSError::Thrown(value) => value,
                _ => {
                    if std::env::var_os("PIXI_TRACE_ERRORS").is_some() {
                        let stack = self.formatted_js_stack();
                        eprintln!("[EXC] err={error} stack=[{stack}]");
                    }
                    // Host-originated errors (pixi_byte's own `TypeError`
                    // & co.) are caught by scripts as real Error instances so
                    // `e instanceof TypeError` behaves like the platform.
                    crate::builtins::error_object::js_value_from_error(self, error)
                }
            };
            self.stack.push(value);
            *pc = catch_target;
            return Ok(());
        }
        if let Some(finally_target) = handler.finally_target {
            pending_finally.push(PendingFinally::Throw(error));
            *pc = finally_target;
            return Ok(());
        }
        Err(error)
    }

    fn redirect_return(
        &mut self,
        value: JSValue,
        handlers: &mut Vec<TryHandler>,
        pending_finally: &mut Vec<PendingFinally>,
        pc: &mut usize,
    ) -> Option<JSValue> {
        while let Some(handler) = handlers.pop() {
            if let Some(finally_target) = handler.finally_target {
                self.current_frame_mut().env = handler.env;
                pending_finally.push(PendingFinally::Return(value));
                *pc = finally_target;
                return None;
            }
        }
        Some(value)
    }

    /// バイトコードを実行（トップレベルはグローバル環境を使用）
    fn execute_load_var_get_index(
        &mut self,
        name: NameId,
        chunk: &BytecodeChunk,
        key_scratch: &mut String,
    ) -> JSResult<ControlFlow> {
        self.execute_opcode(&Opcode::LoadVar(name), chunk, key_scratch)?;
        self.execute_opcode(&Opcode::GetIndex, chunk, key_scratch)
    }

    fn indirect_eval(vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
        vm.eval_source(args.get(1), None)
    }

    fn eval_source(
        &mut self,
        input: Option<&JSValue>,
        caller: Option<&BytecodeChunk>,
    ) -> JSResult<JSValue> {
        let Some(source) = input.and_then(JSValue::as_string) else {
            return Ok(input.cloned().unwrap_or_else(JSValue::undefined));
        };
        if self.frames.len() >= 256 {
            return Err(JSError::RangeError(
                "Maximum call stack size exceeded".into(),
            ));
        }
        let source = crate::async_lowering::lower_async_await(source);
        let ast = crate::Parser::new(crate::Lexer::new(&source))?.parse()?;
        let (compiler, env, this, target) = if let Some(chunk) = caller {
            let frame = self.current_frame();
            // Name ids are table-local. Direct eval must share both the
            // caller's intern table and its live variable bindings.
            (
                crate::Compiler::with_shared_intern(Rc::clone(&chunk.intern)),
                frame.env.borrow().clone(),
                frame.this.clone(),
                frame.new_target.clone(),
            )
        } else {
            (
                crate::Compiler::new(),
                Environment::new(),
                JSValue::from_object(Rc::clone(&self.global_object)),
                JSValue::undefined(),
            )
        };
        let code = compiler.compile(ast)?;
        self.with_call_frame(env, this, target, Rc::new(code), None)
    }

    fn execute_opcode(
        &mut self,
        opcode: &Opcode,
        chunk: &BytecodeChunk,
        key_scratch: &mut String,
    ) -> JSResult<ControlFlow> {
        match opcode {
            Opcode::LoadConst(idx) => {
                let value = chunk.constants[*idx].clone();
                self.stack.push(value);
            }
            // 最適化で `LoadVar` + `GetIndex` が融合された命令。
            Opcode::LoadVarGetIndex(name) => {
                return self.execute_load_var_get_index(*name, chunk, key_scratch);
            }
            Opcode::LoadVar(name) | Opcode::LoadConstructor(name) => {
                let value = if let Some(val) = self.current_env().borrow().get_lexical(*name) {
                    val
                } else {
                    let intern = chunk.intern.borrow();
                    let name_str = intern.name(*name);
                    if matches!(opcode, Opcode::LoadConstructor(_))
                        && !self.global_object.borrow().has_property(name_str)
                    {
                        return Err(JSError::ReferenceError(format!(
                            "{name_str} is not defined"
                        )));
                    }
                    self.global_object.borrow().get(name_str)
                };
                self.stack.push(value);
            }
            Opcode::StoreVar(name) => {
                if let Some(value) = self.stack.pop() {
                    // 既存のスコープチェーンに存在すれば set、なければ現在の env に define
                    if !self.current_env().borrow().set(*name, value.clone()) {
                        let is_global = self.current_env().borrow().outer().is_none();
                        if is_global {
                            let intern = chunk.intern.borrow();
                            let name_str = intern.name(*name);
                            self.global_object.borrow_mut().set_str(name_str, value);
                        } else {
                            let intern = chunk.intern.borrow();
                            let name_str = intern.name(*name);
                            if self.global_object.borrow().has_property(name_str) {
                                self.global_object.borrow_mut().set_str(name_str, value);
                            } else {
                                self.current_env().borrow().define(*name, value);
                            }
                        }
                    }
                } else {
                    return Err(JSError::InternalError("Stack underflow".to_string()));
                }
            }
            Opcode::DefineVar(name) => {
                let value = self.pop()?;
                let is_global = self.current_env().borrow().outer().is_none();
                if is_global {
                    let intern = chunk.intern.borrow();
                    let name_str = intern.name(*name);
                    self.global_object.borrow_mut().set_str(name_str, value);
                } else {
                    self.current_env().borrow().define(*name, value);
                }
            }
            Opcode::DefineVarIfAbsent(name) => {
                let value = self.pop()?;
                let is_global = self.current_env().borrow().outer().is_none();
                if is_global {
                    let intern = chunk.intern.borrow();
                    let name_str = intern.name(*name);
                    if self.global_object.borrow().get(name_str).is_undefined() {
                        self.global_object.borrow_mut().set_str(name_str, value);
                    }
                } else {
                    self.current_env().borrow().define_if_absent(*name, value);
                }
            }
            Opcode::EnterScope => {
                let outer = self.current_env();
                self.current_frame_mut().env =
                    Rc::new(RefCell::new(Environment::with_outer(outer)));
            }
            Opcode::CloneScope(names) => {
                let current = self.current_env();
                let outer = current.borrow().outer().ok_or_else(|| {
                    JSError::InternalError("Cannot clone the outermost scope".to_string())
                })?;
                let next = Environment::with_outer(outer);
                for name in names {
                    let value = current
                        .borrow()
                        .get_lexical(*name)
                        .unwrap_or(JSValue::undefined());
                    next.define(*name, value);
                }
                self.current_frame_mut().env = Rc::new(RefCell::new(next));
                self.reclaim_exited_scope(&current);
            }
            Opcode::ExitScope => {
                let leaving = self.current_env();
                let outer = leaving.borrow().outer().ok_or_else(|| {
                    JSError::InternalError("Cannot exit the outermost scope".to_string())
                })?;
                self.current_frame_mut().env = outer;
                self.reclaim_exited_scope(&leaving);
            }
            Opcode::Pop => {
                self.stack.pop();
            }
            Opcode::Dup => {
                let value = self
                    .stack
                    .last()
                    .cloned()
                    .ok_or_else(|| JSError::InternalError("Stack underflow".to_string()))?;
                self.stack.push(value);
            }
            Opcode::Dup2 => {
                let length = self.stack.len();
                if length < 2 {
                    return Err(JSError::InternalError("Stack underflow".to_string()));
                }
                let first = self.stack[length - 2].clone();
                let second = self.stack[length - 1].clone();
                self.stack.push(first);
                self.stack.push(second);
            }

            Opcode::LoadThis => {
                if !self.current_frame().this_initialized {
                    return Err(JSError::ReferenceError(
                        "Cannot access this before super()".into(),
                    ));
                }
                let value = self.current_frame().this.clone();
                self.stack.push(value);
            }

            // 算術演算
            Opcode::Add => self.add_op()?,
            Opcode::Sub => self.binary_arithmetic_op(ArithmeticOp::Sub)?,
            Opcode::Mul => self.binary_arithmetic_op(ArithmeticOp::Mul)?,
            Opcode::Div => self.binary_arithmetic_op(ArithmeticOp::Div)?,
            Opcode::Mod => self.binary_arithmetic_op(ArithmeticOp::Mod)?,
            Opcode::Power => self.binary_arithmetic_op(ArithmeticOp::Power)?,

            // 単項演算
            Opcode::Neg => {
                let value = self.pop()?;
                // 数値の高速経路（Increment/Decrement と同じ理由）。
                if value.is_number() {
                    let result = -value.as_number().unwrap();
                    self.stack.push(JSValue::from_number(result));
                } else {
                    let value = self.to_primitive(value, PrimitiveHint::Number)?;
                    self.stack.push(match value.kind() {
                        JsValueKind::BigInt => {
                            let v = value.as_bigint().unwrap();
                            JSValue::from_bigint(-v.clone())
                        }
                        _ => JSValue::from_number(-value.to_number()),
                    });
                }
            }
            Opcode::Not => {
                let value = self.pop()?;
                // 数値の高速経路: 0 と NaN のみ偽。
                if value.is_number() {
                    let n = value.as_number().unwrap();
                    self.stack.push(JSValue::from_bool(n == 0.0 && !n.is_nan()));
                } else {
                    self.stack.push(JSValue::from_bool(!value.to_boolean()));
                }
            }
            Opcode::BitNot => {
                let value = self.pop()?;
                // 数値の高速経路（Neg と同じ理由）。
                if value.is_number() {
                    let result = !to_int32(value.as_number().unwrap());
                    self.stack.push(JSValue::from_number(result as f64));
                } else {
                    let value = self.to_primitive(value, PrimitiveHint::Number)?;
                    self.stack.push(match value.kind() {
                        JsValueKind::BigInt => {
                            let v = value.as_bigint().unwrap();
                            JSValue::from_bigint(!v.clone())
                        }
                        _ => JSValue::from_number((!to_int32(value.to_number())) as f64),
                    });
                }
            }
            Opcode::Increment | Opcode::Decrement => {
                let value = self.pop()?;
                let increment = matches!(opcode, Opcode::Increment);
                // 数値の高速経路: ループカウンタ更新で毎回実行されるため、
                // to_primitive / kind() の多段判定を経由しない。
                if value.is_number() {
                    let n = value.as_number().unwrap();
                    let result = if increment { n + 1.0 } else { n - 1.0 };
                    self.stack.push(JSValue::from_number(result));
                } else {
                    let value = self.to_primitive(value, PrimitiveHint::Number)?;
                    self.stack.push(match value.kind() {
                        JsValueKind::BigInt => {
                            let v = value.as_bigint().unwrap();
                            JSValue::from_bigint(if increment {
                                v + BigInt::from(1)
                            } else {
                                v - BigInt::from(1)
                            })
                        }
                        _ => JSValue::from_number(if increment {
                            value.to_number() + 1.0
                        } else {
                            value.to_number() - 1.0
                        }),
                    });
                }
            }

            // 比較演算
            Opcode::Eq => self.comparison_op(|a, b| a.abstract_equals(b))?,
            Opcode::NotEq => self.comparison_op(|a, b| !a.abstract_equals(b))?,
            Opcode::StrictEq => self.comparison_op(|a, b| a.strict_equals(b))?,
            Opcode::StrictNotEq => self.comparison_op(|a, b| !a.strict_equals(b))?,
            Opcode::Lt => self.numeric_comparison_op(|o| o.is_lt())?,
            Opcode::Gt => self.numeric_comparison_op(|o| o.is_gt())?,
            Opcode::LtEq => self.numeric_comparison_op(|o| o.is_le())?,
            Opcode::GtEq => self.numeric_comparison_op(|o| o.is_ge())?,
            Opcode::In => {
                let object = self.pop()?;
                let key_value = self.pop()?;
                let key = key_str(&key_value, key_scratch);
                let object = match &object.kind() {
                    JsValueKind::Object => Some(Rc::clone(&object.as_object().unwrap())),
                    JsValueKind::Function
                    | JsValueKind::ArrowFunction
                    | JsValueKind::BoundFunction => self.user_function_object(&object),
                    _ => None,
                };
                let Some(object) = object else {
                    return Err(JSError::TypeError(
                        "right-hand side of 'in' is not an object".to_string(),
                    ));
                };
                let contains = object.borrow().has_property(key);
                self.stack.push(JSValue::from_bool(contains));
            }
            Opcode::Instanceof => {
                let constructor = self.pop()?;
                let value = self.pop()?;
                let constructor_object = match constructor.kind() {
                    JsValueKind::Object => {
                        let object = constructor.as_object().unwrap();
                        Some(object)
                    }
                    JsValueKind::Function => self.user_function_object(&constructor),
                    _ => None,
                };
                let Some(constructor_object) = constructor_object else {
                    return Err(JSError::TypeError(
                        "right-hand side of 'instanceof' is not an object".to_string(),
                    ));
                };

                let host_has_instance = constructor_object
                    .borrow()
                    .get(crate::value::jsobject::HOST_HAS_INSTANCE);
                if host_has_instance.is_callable() && !host_has_instance.is_object() {
                    let result = self.call(host_has_instance, constructor.clone(), vec![value])?;
                    self.stack.push(JSValue::from_bool(result.to_boolean()));
                    return Ok(ControlFlow::Continue);
                }

                let regexp_constructor = self.global_object.borrow().get("RegExp");
                if let Some(regexp_constructor) = regexp_constructor.as_object()
                    && Rc::ptr_eq(&constructor_object, &regexp_constructor)
                {
                    let is_regexp = matches!(
                        &value.kind(),
                        JsValueKind::Object if crate::builtins::regexp::is_regexp(&value.as_object().unwrap())
                    );
                    self.stack.push(JSValue::from_bool(is_regexp));
                    return Ok(ControlFlow::Continue);
                }

                let Some(target_prototype) =
                    constructor_object.borrow().get("prototype").as_object()
                else {
                    let keys = constructor_object.borrow().keys();
                    let stack = self
                        .frames
                        .iter()
                        .filter_map(|frame| frame.function_name.as_ref().map(FunctionName::as_str))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    return Err(JSError::TypeError(format!(
                        "constructor has a non-object prototype (own properties: {keys:?}, JS stack: {stack})"
                    )));
                };
                let Some(object) = value
                    .as_object()
                    .or_else(|| self.user_function_object(&value))
                else {
                    self.stack.push(JSValue::from_bool(false));
                    return Ok(ControlFlow::Continue);
                };
                let mut prototype = object.borrow().get_prototype();
                let mut matches = false;
                while let Some(current) = prototype {
                    if Rc::ptr_eq(&current, &target_prototype) {
                        matches = true;
                        break;
                    }
                    prototype = current.borrow().get_prototype();
                }
                self.stack.push(JSValue::from_bool(matches));
            }

            // 論理演算
            Opcode::And => {
                let b = self.pop()?;
                let a = self.pop()?;
                // JavaScriptの && は短絡評価で、最初の falsy な値か最後の値を返す。
                // 数値の高速経路: 0 と NaN のみ偽（to_boolean の多段判定を回避）。
                let a_is_truthy = if a.is_number() {
                    let n = a.as_number().unwrap();
                    n != 0.0 && !n.is_nan()
                } else {
                    a.to_boolean()
                };
                if !a_is_truthy {
                    self.stack.push(a);
                } else {
                    self.stack.push(b);
                }
            }
            Opcode::Or => {
                let b = self.pop()?;
                let a = self.pop()?;
                // JavaScriptの || は短絡評価で、最初の truthy な値か最後の値を返す。
                let a_is_truthy = if a.is_number() {
                    let n = a.as_number().unwrap();
                    n != 0.0 && !n.is_nan()
                } else {
                    a.to_boolean()
                };
                if a_is_truthy {
                    self.stack.push(a);
                } else {
                    self.stack.push(b);
                }
            }

            // ビット演算
            Opcode::BitAnd => self.bitwise_op(BitwiseOp::And)?,
            Opcode::BitOr => self.bitwise_op(BitwiseOp::Or)?,
            Opcode::BitXor => self.bitwise_op(BitwiseOp::Xor)?,
            Opcode::LeftShift => self.bitwise_op(BitwiseOp::LeftShift)?,
            Opcode::RightShift => self.bitwise_op(BitwiseOp::RightShift)?,
            Opcode::UnsignedRightShift => {
                let b = self.pop()?;
                let a = self.pop()?;
                // 数値どうしの高速経路（bitwise_op と同じ理由）。
                if a.is_number() && b.is_number() {
                    let a_u32 = to_uint32(a.as_number().unwrap());
                    let b_u32 = to_uint32(b.as_number().unwrap());
                    self.stack
                        .push(JSValue::from_number((a_u32 >> (b_u32 & 0x1f)) as f64));
                    return Ok(ControlFlow::Continue);
                }
                let a = self.to_primitive(a, PrimitiveHint::Number)?;
                let b = self.to_primitive(b, PrimitiveHint::Number)?;
                if a.is_bigint() || b.is_bigint() {
                    return Err(JSError::TypeError(
                        "BigInts have no unsigned right shift".into(),
                    ));
                }
                let a_u32 = to_uint32(a.to_number());
                let b_u32 = to_uint32(b.to_number());
                self.stack
                    .push(JSValue::from_number((a_u32 >> (b_u32 & 0x1f)) as f64));
            }

            // 配列・オブジェクト操作
            Opcode::NewArray(_size) => {
                self.stack.push(self.array_from_values(Vec::new()));
            }
            Opcode::NewObject => {
                use crate::value::JSObject;
                use std::cell::RefCell;
                use std::rc::Rc;
                let obj = JSObject::with_prototype(Some(Rc::clone(&self.object_prototype)));
                self.stack
                    .push(JSValue::from_object(Rc::new(RefCell::new(obj))));
            }
            Opcode::NewRegExp(pattern, flags) => {
                self.stack
                    .push(crate::builtins::regexp::create(pattern, flags));
            }
            Opcode::GetSuperProperty { is_static } => {
                let key_value = self.pop()?;
                let parent = self.pop()?;
                if !self.current_frame().this_initialized {
                    return Err(JSError::ReferenceError(
                        "Must call super() before accessing this".into(),
                    ));
                }
                let base = if *is_static {
                    parent
                } else {
                    self.resolve_method_property(&parent, "prototype")?
                };
                let object = base
                    .as_object()
                    .or_else(|| self.user_function_object(&base))
                    .ok_or_else(|| JSError::TypeError("Invalid super property base".into()))?;
                let property = object
                    .borrow()
                    .lookup_property_descriptor(key_str(&key_value, key_scratch));
                let value = match property {
                    Some(property) => match property.getter {
                        Some(getter) => {
                            self.call(getter, self.current_frame().this.clone(), Vec::new())?
                        }
                        None => property.value,
                    },
                    None => JSValue::undefined(),
                };
                self.stack.push(value);
            }
            Opcode::GetProperty => {
                let key = self.pop()?;
                let obj = self.pop()?;

                match &obj.kind() {
                    JsValueKind::Object => {
                        let obj_ref = obj.as_object().unwrap();
                        // 文字列キーは as_string() で借用し、スクラッチバッファを汚さない
                        let key_str = key_str(&key, key_scratch);

                        // 自身 → プロトタイプチェーンを 1 パスで探索する。
                        // 以前は own / 継承 を別々に引いていたので、ヒット時にも
                        // ハッシュマップを 3〜4 回参照していた。
                        let property = { obj_ref.borrow().lookup_property_descriptor(key_str) };

                        if let Some(prop) = property {
                            if let Some(getter) = prop.getter {
                                let result = self.call(getter, obj.clone(), vec![])?;
                                self.stack.push(result);
                            } else {
                                self.stack.push(prop.value);
                            }
                            return Ok(ControlFlow::Continue);
                        }

                        let host_getter = {
                            obj_ref
                                .borrow()
                                .get(crate::value::jsobject::HOST_GET_PROPERTY)
                        };

                        if host_getter.is_callable() && !host_getter.is_object() {
                            let result = self.call(host_getter, obj.clone(), vec![key.clone()])?;
                            self.stack.push(result);

                            return Ok(ControlFlow::Continue);
                        }

                        // 上の 1 パス探索でプロトタイプチェーンまで見ているので、
                        // ここに来るのは「どこにも無い」場合だけ。
                        let value = self.object_fallback_property(&obj_ref, key_str);
                        self.stack.push(value);
                    }
                    JsValueKind::Function | JsValueKind::ArrowFunction => {
                        let key_str = key_str(&key, key_scratch);
                        let object = self.user_function_object(&obj);
                        if let Some(object) = object {
                            let property = object.borrow().lookup_property_descriptor(key_str);
                            match property {
                                Some(prop) => {
                                    if let Some(getter) = prop.getter {
                                        let value = self.call(getter, obj.clone(), Vec::new())?;
                                        self.stack.push(value);
                                    } else {
                                        self.stack.push(prop.value);
                                    }
                                }
                                None => self.stack.push(JSValue::undefined()),
                            }
                        } else {
                            let value = self.function_prototype.borrow().get(key_str);
                            self.stack.push(value);
                        }
                    }
                    JsValueKind::NativeFunction => {
                        let key_str = key_str(&key, key_scratch);
                        let value = self
                            .user_function_object(&obj)
                            .map(|properties| properties.borrow().get(key_str))
                            .unwrap_or_else(|| self.function_prototype.borrow().get(key_str));
                        self.stack.push(value);
                    }
                    JsValueKind::String => {
                        let string = obj.as_string().unwrap();
                        let key = key_str(&key, key_scratch);
                        if key == "length" {
                            self.stack
                                .push(JSValue::from_number(string.encode_utf16().count() as f64));
                        } else if let Ok(index) = key.parse::<usize>() {
                            let value = string
                                .chars()
                                .nth(index)
                                .map(JSValue::from_char)
                                .unwrap_or(JSValue::undefined());
                            self.stack.push(value);
                        } else {
                            let value = self.string_prototype.borrow().get(key);
                            self.stack.push(value);
                        }
                    }
                    JsValueKind::Number => {
                        let key = key_str(&key, key_scratch);
                        let value = self.number_prototype.borrow().get(key);
                        self.stack.push(value);
                    }
                    _ => {
                        self.stack.push(JSValue::undefined());
                    }
                }
            }
            Opcode::GetIndex => {
                let key = self.pop()?;
                let obj = self.pop()?;

                match &obj.kind() {
                    JsValueKind::Object => {
                        let obj_ref = obj.as_object().unwrap();
                        // Fast path for arrays with integer indices
                        if obj_ref.borrow().is_array() {
                            if key.is_number() {
                                let idx = key.as_number().unwrap();
                                if idx >= 0.0 && idx.is_finite() && idx.fract() == 0.0 {
                                    let idx_usize = idx as usize;
                                    let value = obj_ref.borrow().get_index(idx_usize);
                                    self.stack.push(value);
                                    return Ok(ControlFlow::Continue);
                                }
                            } else if key.is_string() {
                                if let Some(idx_str) = key.as_string()
                                    && let Ok(idx) = idx_str.parse::<usize>()
                                {
                                    let value = obj_ref.borrow().get_index(idx);
                                    self.stack.push(value);
                                    return Ok(ControlFlow::Continue);
                                }
                            } else {
                                let num = key.to_number();
                                if num >= 0.0 && num.is_finite() && num.fract() == 0.0 {
                                    let idx_usize = num as usize;
                                    let value = obj_ref.borrow().get_index(idx_usize);
                                    self.stack.push(value);
                                    return Ok(ControlFlow::Continue);
                                }
                            }
                        }

                        let key_str_val = key_str(&key, key_scratch);

                        let maybe_prop = { obj_ref.borrow().get_property_descriptor(key_str_val) };

                        if let Some(prop) = maybe_prop {
                            if let Some(getter) = prop.getter.clone() {
                                let result = self.call(getter, obj.clone(), vec![])?;
                                self.stack.push(result);
                                return Ok(ControlFlow::Continue);
                            }
                            self.stack.push(prop.value.clone());
                            return Ok(ControlFlow::Continue);
                        }

                        if let Some(prop) = inherited_property_descriptor(&obj_ref, key_str_val) {
                            if let Some(getter) = prop.getter {
                                let result = self.call(getter, obj.clone(), vec![])?;
                                self.stack.push(result);
                            } else {
                                self.stack.push(prop.value);
                            }
                            return Ok(ControlFlow::Continue);
                        }

                        let host_getter = {
                            obj_ref
                                .borrow()
                                .get(crate::value::jsobject::HOST_GET_PROPERTY)
                        };

                        if host_getter.is_callable() && !host_getter.is_object() {
                            let result = self.call(host_getter, obj.clone(), vec![key.clone()])?;
                            self.stack.push(result);
                            return Ok(ControlFlow::Continue);
                        }

                        let value = {
                            let object = obj_ref.borrow();
                            if object.has_property(key_str_val) {
                                object.get(key_str_val)
                            } else {
                                drop(object);
                                self.object_fallback_property(&obj_ref, key_str_val)
                            }
                        };

                        self.stack.push(value);
                    }
                    JsValueKind::Function | JsValueKind::ArrowFunction => {
                        let key_str_val = key_str(&key, key_scratch);
                        let object = self.user_function_object(&obj);
                        if let Some(object) = object {
                            let descriptor = object.borrow().get_property_descriptor(key_str_val);
                            if let Some(getter) = descriptor.and_then(|property| property.getter) {
                                let value = self.call(getter, obj.clone(), Vec::new())?;
                                self.stack.push(value);
                            } else {
                                let value = object.borrow().get(key_str_val);
                                self.stack.push(value);
                            }
                        } else {
                            let value = self.function_prototype.borrow().get(key_str_val);
                            self.stack.push(value);
                        }
                    }
                    JsValueKind::NativeFunction => {
                        let key_str_val = key_str(&key, key_scratch);
                        let value = self
                            .user_function_object(&obj)
                            .map(|properties| properties.borrow().get(key_str_val))
                            .unwrap_or_else(|| self.function_prototype.borrow().get(key_str_val));
                        self.stack.push(value);
                    }
                    JsValueKind::String => {
                        let string = obj.as_string().unwrap();
                        let key_str_val = key_str(&key, key_scratch);
                        if key_str_val == "length" {
                            self.stack
                                .push(JSValue::from_number(string.encode_utf16().count() as f64));
                        } else if let Ok(index) = key_str_val.parse::<usize>() {
                            let value = string
                                .chars()
                                .nth(index)
                                .map(JSValue::from_char)
                                .unwrap_or(JSValue::undefined());
                            self.stack.push(value);
                        } else {
                            let value = self.string_prototype.borrow().get(key_str_val);
                            self.stack.push(value);
                        }
                    }
                    JsValueKind::Number => {
                        let key_str_val = key_str(&key, key_scratch);
                        let value = self.number_prototype.borrow().get(key_str_val);
                        self.stack.push(value);
                    }
                    _ => {
                        self.stack.push(JSValue::undefined());
                    }
                }
            }
            Opcode::SetProperty { strict } => {
                let value = self.pop()?;
                let key = self.pop()?;
                let obj = self.pop()?;
                self.set_object_property(&obj, key, value.clone(), key_scratch, *strict)?;
                self.stack.push(value);
            }
            Opcode::SetIndex => {
                let value = self.pop()?;
                let key = self.pop()?;
                let obj = self.pop()?;
                if let JsValueKind::Object = &obj.kind() {
                    let obj_ref = obj.as_object().unwrap();
                    if obj_ref.borrow().is_array() {
                        if key.is_number() {
                            let idx = key.as_number().unwrap();
                            if idx >= 0.0 && idx.is_finite() && idx.fract() == 0.0 {
                                let idx_usize = idx as usize;
                                obj_ref.borrow_mut().set_index(idx_usize, value.clone());
                                self.stack.push(value);
                                return Ok(ControlFlow::Continue);
                            }
                        } else if key.is_string() {
                            if let Some(idx_str) = key.as_string()
                                && let Ok(idx) = idx_str.parse::<usize>()
                            {
                                obj_ref.borrow_mut().set_index(idx, value.clone());
                                self.stack.push(value);
                                return Ok(ControlFlow::Continue);
                            }
                        } else {
                            let num = key.to_number();
                            if num >= 0.0 && num.is_finite() && num.fract() == 0.0 {
                                let idx_usize = num as usize;
                                obj_ref.borrow_mut().set_index(idx_usize, value.clone());
                                self.stack.push(value);
                                return Ok(ControlFlow::Continue);
                            }
                        }
                    }
                }
                self.set_object_property(&obj, key, value.clone(), key_scratch, false)?;
                self.stack.push(value);
            }
            Opcode::SetPropertyKeepOld { strict } => {
                let value = self.pop()?;
                let old_value = self.pop()?;
                let key = self.pop()?;
                let obj = self.pop()?;
                self.set_object_property(&obj, key, value, key_scratch, *strict)?;
                self.stack.push(old_value);
            }
            Opcode::SetIndexKeepOld => {
                let value = self.pop()?;
                let old_value = self.pop()?;
                let key = self.pop()?;
                let obj = self.pop()?;
                if let JsValueKind::Object = &obj.kind() {
                    let obj_ref = obj.as_object().unwrap();
                    if obj_ref.borrow().is_array() {
                        if key.is_number() {
                            let idx = key.as_number().unwrap();
                            if idx >= 0.0 && idx.is_finite() && idx.fract() == 0.0 {
                                let idx_usize = idx as usize;
                                obj_ref.borrow_mut().set_index(idx_usize, value.clone());
                                self.stack.push(old_value);
                                return Ok(ControlFlow::Continue);
                            }
                        } else if key.is_string() {
                            if let Some(idx_str) = key.as_string()
                                && let Ok(idx) = idx_str.parse::<usize>()
                            {
                                obj_ref.borrow_mut().set_index(idx, value.clone());
                                self.stack.push(old_value);
                                return Ok(ControlFlow::Continue);
                            }
                        } else {
                            let num = key.to_number();
                            if num >= 0.0 && num.is_finite() && num.fract() == 0.0 {
                                let idx_usize = num as usize;
                                obj_ref.borrow_mut().set_index(idx_usize, value.clone());
                                self.stack.push(old_value);
                                return Ok(ControlFlow::Continue);
                            }
                        }
                    }
                }
                self.set_object_property(&obj, key, value, key_scratch, false)?;
                self.stack.push(old_value);
            }
            Opcode::DeleteProperty => {
                let key_value = self.pop()?;
                let key = key_str(&key_value, key_scratch);
                let object = self.pop()?;
                let object = match &object.kind() {
                    JsValueKind::Object => Some(object.as_object().unwrap()),
                    JsValueKind::Function
                    | JsValueKind::ArrowFunction
                    | JsValueKind::BoundFunction
                    | JsValueKind::NativeFunction => self.user_function_object(&object),
                    _ => None,
                };
                let Some(object) = object else {
                    return Err(JSError::TypeError(
                        "Cannot delete property on non-object".to_string(),
                    ));
                };
                let deleted = object.borrow_mut().delete(key);
                self.stack.push(JSValue::from_bool(deleted));
            }
            Opcode::ArrayPush => {
                // スタック: [array, value, index]
                let index = self.pop()?;
                let value = self.pop()?;

                // 配列はスタックの一番下にあるが、ポップしない
                if let Some(v) = self.stack.last()
                    && JsValueKind::Object == v.kind()
                {
                    let obj_ref = value.as_object().unwrap();
                    let idx_num = index.to_number() as usize;
                    obj_ref.borrow_mut().set_index(idx_num, value);
                    // Update length if index >= current length
                    let current_len = obj_ref.borrow().get("length").to_number() as usize;
                    if idx_num >= current_len {
                        obj_ref.borrow_mut().set(
                            "length".to_string(),
                            JSValue::from_number((idx_num + 1) as f64),
                        );
                    }
                } else {
                    return Err(JSError::TypeError("ArrayPush: not an object".to_string()));
                }
            }
            Opcode::ArrayAppend => {
                let value = self.pop()?;
                let array = self.pop()?;
                let JsValueKind::Object = &array.kind() else {
                    return Err(JSError::TypeError("ArrayAppend: not an array".to_string()));
                };
                let array_ref = array.as_object().unwrap();
                let index = array_ref.borrow().get("length").to_number() as usize;
                array_ref.borrow_mut().set_index(index, value);
                array_ref.borrow_mut().set(
                    "length".to_string(),
                    JSValue::from_number((index + 1) as f64),
                );
                self.stack.push(array);
            }
            Opcode::ArrayAppendHole => {
                let array = self.pop()?;
                let JsValueKind::Object = &array.kind() else {
                    return Err(JSError::TypeError(
                        "ArrayAppendHole: not an array".to_string(),
                    ));
                };
                let array_ref = array.as_object().unwrap();
                let index = array_ref.borrow().get("length").to_number() as usize;
                array_ref.borrow_mut().set(
                    "length".to_string(),
                    JSValue::from_number((index + 1) as f64),
                );
                self.stack.push(array);
            }
            Opcode::ArrayExtend => {
                let iterable = self.pop()?;
                let array = self.pop()?;
                let values = self.collect_iterable_values(iterable)?;
                let JsValueKind::Object = &array.kind() else {
                    return Err(JSError::TypeError("ArrayExtend: not an array".to_string()));
                };
                let array_ref = array.as_object().unwrap();
                let mut index = array_ref.borrow().get("length").to_number() as usize;
                for value in values {
                    array_ref.borrow_mut().set_index(index, value);
                    index += 1;
                }
                array_ref
                    .borrow_mut()
                    .set("length".to_string(), JSValue::from_number(index as f64));
                self.stack.push(array);
            }
            Opcode::ObjectSetProperty => {
                // スタック: [object, value, key]
                let key = self.pop()?;
                let value = self.pop()?;

                // オブジェクトはスタックの一番下にあるが、ポップしない
                if let Some(v) = self.stack.last()
                    && JsValueKind::Object == v.kind()
                {
                    let obj_ref = v.as_object().unwrap();
                    let key_str = key_str(&key, key_scratch);
                    obj_ref.borrow_mut().set(key_str.to_string(), value);
                } else {
                    return Err(JSError::TypeError(
                        "ObjectSetProperty: not an object".to_string(),
                    ));
                }
            }
            Opcode::ObjectSpread => {
                let source = self.pop()?;
                let target = self.stack.last().cloned();
                if let (Some(target), source) = (target, source)
                    && (JsValueKind::Object, JsValueKind::Object) == (target.kind(), source.kind())
                {
                    let target = target.as_object().unwrap();
                    let source = source.as_object().unwrap();
                    let keys = source.borrow().enumerable_keys();
                    for key in keys {
                        let value = source.borrow().get(&key);
                        target.borrow_mut().set(key, value);
                    }
                }
            }
            Opcode::ObjectRest { excluded, dynamic } => {
                let source = self.pop()?;
                // Computed keys sit below the source, pushed in evaluation order.
                // Their property-key coercion matches `GetProperty` and
                // `ObjectSetProperty`, so exclusion compares like with like.
                let mut computed_keys = Vec::with_capacity(*dynamic);
                for _ in 0..*dynamic {
                    let key = self.pop()?;
                    computed_keys.push(key_str(&key, key_scratch).to_string());
                }
                let mut result =
                    crate::value::JSObject::with_prototype(Some(Rc::clone(&self.object_prototype)));
                if let Some(source) = source.as_object() {
                    let intern = chunk.intern.borrow();
                    for key in source.borrow().enumerable_keys() {
                        let is_excluded = excluded.iter().any(|&id| intern.name(id) == key)
                            || computed_keys.contains(&key);
                        if !is_excluded {
                            let value = source.borrow().get(&key);
                            result.set(key, value);
                        }
                    }
                }
                self.stack
                    .push(JSValue::from_object(Rc::new(RefCell::new(result))));
            }
            Opcode::ClassDefineMethod
            | Opcode::ClassDefineGetter
            | Opcode::ClassDefineSetter
            | Opcode::ObjectDefineGetter
            | Opcode::ObjectDefineSetter => {
                let class_member = !matches!(
                    opcode,
                    Opcode::ObjectDefineGetter | Opcode::ObjectDefineSetter
                );
                let (key_value, accessor) = if class_member {
                    let method = self.pop()?;
                    (self.pop()?, method)
                } else {
                    (self.pop()?, self.pop()?)
                };
                let key = key_str(&key_value, key_scratch);
                let target = self.stack.last().cloned().ok_or_else(|| {
                    JSError::TypeError("Object accessor target is missing".to_string())
                })?;
                let object = match target.kind() {
                    JsValueKind::Object => Some(target.as_object().unwrap()),
                    JsValueKind::Function | JsValueKind::ArrowFunction => {
                        self.user_function_object(&target)
                    }
                    _ => None,
                };
                let Some(object) = object else {
                    return Err(JSError::TypeError(
                        "Object accessor target is not an object".to_string(),
                    ));
                };
                if matches!(opcode, Opcode::ClassDefineMethod) {
                    let mut property = crate::value::jsobject::Property::data(accessor);
                    property.enumerable = false;
                    object
                        .borrow_mut()
                        .define_property(key.to_string(), property);
                    return Ok(ControlFlow::Continue);
                }
                let is_getter = matches!(
                    opcode,
                    Opcode::ObjectDefineGetter | Opcode::ClassDefineGetter
                );
                let existing = object.borrow().get_property_descriptor(key);
                object.borrow_mut().define_property(
                    key.to_string(),
                    crate::value::jsobject::Property {
                        value: JSValue::undefined(),
                        enumerable: !class_member,
                        writable: false,
                        configurable: true,
                        getter: if is_getter {
                            Some(accessor.clone())
                        } else {
                            existing
                                .as_ref()
                                .and_then(|property| property.getter.clone())
                        },
                        setter: if is_getter {
                            existing.and_then(|property| property.setter)
                        } else {
                            Some(accessor)
                        },
                    },
                );
            }
            Opcode::CreateFunction(idx) => {
                // 定数プールの関数オブジェクト（BytecodeChunk）をそのままプッシュ
                let func_const = chunk.constants[*idx].clone();
                match func_const.kind() {
                    JsValueKind::Function => {
                        let func_data = func_const.as_function().unwrap();
                        let captured = Some(self.current_env());
                        let func = JSValue::from_function(FunctionData {
                            chunk: Rc::clone(&func_data.chunk),
                            params: func_data.params.clone(),
                            env: captured,
                            name: func_data.name,
                            identity: crate::value::jsvalue::next_function_identity(),
                        });
                        self.stack.push(func);
                    }
                    JsValueKind::ArrowFunction => {
                        let arrow_data = func_const.as_arrow_function().unwrap();
                        let func = JSValue::from_arrow_function(ArrowFunctionData {
                            chunk: Rc::clone(&arrow_data.chunk),
                            params: arrow_data.params.clone(),
                            env: Some(self.current_env()),
                            lexical_this: Some(self.current_frame().this.clone()),
                            lexical_new_target: Some(self.current_frame().new_target.clone()),
                            identity: crate::value::jsvalue::next_function_identity(),
                        });
                        self.stack.push(func);
                    }
                    _other => {
                        // 不正な定数タイプ
                        return Err(JSError::TypeError(
                            "CreateFunction: constant is not a function".to_string(),
                        ));
                    }
                }
            }
            Opcode::CallSuper => {
                let arguments = self.pop()?.as_object().unwrap();
                let values = arguments.borrow();
                let args = (0..values.get("length").to_number() as usize)
                    .map(|i| values.get_index(i))
                    .collect();
                let base = self.pop()?;
                let frame = self.current_frame();
                let result = self.construct_inner(
                    base,
                    args,
                    Some(frame.new_target.clone()),
                    None,
                    Some(frame.this.clone()),
                )?;
                let frame = self.current_frame_mut();
                if frame.this_initialized {
                    return Err(JSError::ReferenceError("super() was already called".into()));
                }
                frame.this = result.clone();
                frame.this_initialized = true;
                self.stack.push(result);
            }
            Opcode::ClassHeritage => {
                let parent = self.pop()?;
                let constructor = self.pop()?;
                let class = self.user_function_object(&constructor).unwrap();
                let prototype = class.borrow().get("prototype").as_object().unwrap();
                if parent.is_null() {
                    prototype.borrow_mut().set_prototype(None);
                } else {
                    let base = match parent.kind() {
                        JsValueKind::Function | JsValueKind::BoundFunction => {
                            self.user_function_object(&parent)
                        }
                        JsValueKind::Object => parent
                            .as_object()
                            .filter(|o| !o.borrow().get("__construct__").is_undefined()),
                        _ => None,
                    }
                    .ok_or_else(|| JSError::TypeError("Class extends a non-constructor".into()))?;
                    let base_proto = self.resolve_method_property(&parent, "prototype")?;
                    if !base_proto.is_null() && !base_proto.is_object() {
                        return Err(JSError::TypeError("Invalid superclass prototype".into()));
                    }
                    class.borrow_mut().set_prototype(Some(base));
                    prototype.borrow_mut().set_prototype(base_proto.as_object());
                }
            }
            Opcode::CallFunction(arg_count) => {
                // スタック: [..., arg1, arg2, ..., func]
                let mut args = Vec::with_capacity(*arg_count);
                for _ in 0..*arg_count {
                    args.push(self.pop()?);
                }
                // argsは逆順なので反転
                args.reverse();

                let func = self.pop()?;
                let this = JSValue::from_object(self.global_object.clone());

                let result = self.call(func, this, args)?;

                self.stack.push(result);
            }
            Opcode::CallFunctionNamed(arg_count, name) => {
                let mut args = Vec::with_capacity(*arg_count);
                for _ in 0..*arg_count {
                    args.push(self.pop()?);
                }
                args.reverse();
                let func = self.pop()?;
                if name == "eval"
                    && func.as_native_function().is_some_and(|f| {
                        std::ptr::fn_addr_eq(f, Self::indirect_eval as crate::NativeFunctionType)
                    })
                {
                    let result = self.eval_source(args.first(), Some(chunk))?;
                    self.stack.push(result);
                    return Ok(ControlFlow::Continue);
                }
                if func.is_undefined() || func.is_null() {
                    return Err(JSError::TypeError(format!(
                        "function '{name}' is not callable (found {})",
                        func.type_of()
                    )));
                }
                let this = JSValue::from_object(self.global_object.clone());
                let result = self.call(func, this, args)?;
                self.stack.push(result);
            }
            Opcode::CallFunctionArray => {
                let arguments = self.pop()?;
                let Some(arguments) = arguments.as_object() else {
                    return Err(JSError::TypeError(
                        "CallFunctionArray: arguments are not an array".to_string(),
                    ));
                };
                let length = arguments.borrow().get("length").to_number() as usize;
                let args = (0..length)
                    .map(|index| arguments.borrow().get_index(index))
                    .collect();
                let func = self.pop()?;
                if func.is_undefined() || func.is_null() {
                    return Err(JSError::TypeError(format!(
                        "spread call target is not callable (found {})",
                        func.type_of()
                    )));
                }
                let this = JSValue::from_object(self.global_object.clone());
                let result = self.call(func, this, args)?;
                self.stack.push(result);
            }
            Opcode::CallFunctionOptionalArray => {
                let arguments = self.pop()?;
                let Some(arguments) = arguments.as_object() else {
                    return Err(JSError::TypeError(
                        "CallFunctionOptionalArray: arguments are not an array".to_string(),
                    ));
                };
                let length = arguments.borrow().get("length").to_number() as usize;
                let args = (0..length)
                    .map(|index| arguments.borrow().get_index(index))
                    .collect();
                let func = self.pop()?;
                if func.is_undefined() || func.is_null() {
                    self.stack.push(JSValue::undefined());
                } else {
                    let this = JSValue::from_object(self.global_object.clone());
                    let result = self.call(func, this, args)?;
                    self.stack.push(result);
                }
            }
            Opcode::CallFunctionOptional(arg_count) => {
                let mut args = Vec::with_capacity(*arg_count);
                for _ in 0..*arg_count {
                    args.push(self.pop()?);
                }
                args.reverse();
                let func = self.pop()?;
                if func.is_null() || func.is_undefined() {
                    self.stack.push(JSValue::undefined());
                } else {
                    let this = JSValue::from_object(self.global_object.clone());
                    let result = self.call(func, this, args)?;
                    self.stack.push(result);
                }
            }
            Opcode::CallMethodOptionalArray => {
                let arguments = self.pop()?;
                let Some(arguments) = arguments.as_object() else {
                    return Err(JSError::TypeError(
                        "CallMethodOptionalArray: arguments are not an array".to_string(),
                    ));
                };
                let length = arguments.borrow().get("length").to_number() as usize;
                let args = (0..length)
                    .map(|index| arguments.borrow().get_index(index))
                    .collect();
                let property = self.pop()?;
                let object = self.pop()?;
                if object.is_null() || object.is_undefined() {
                    self.stack.push(JSValue::undefined());
                } else {
                    let key = key_str(&property, key_scratch);
                    let method = self.resolve_method_property(&object, key)?;
                    if method.is_null() || method.is_undefined() {
                        self.stack.push(JSValue::undefined());
                    } else {
                        let result = self.call(method, object, args)?;
                        self.stack.push(result);
                    }
                }
            }
            Opcode::CallMethodOptional(arg_count) => {
                let mut args = Vec::with_capacity(*arg_count);
                for _ in 0..*arg_count {
                    args.push(self.pop()?);
                }
                args.reverse();
                let property = self.pop()?;
                let object = self.pop()?;
                if object.is_null() || object.is_undefined() {
                    self.stack.push(JSValue::undefined());
                } else {
                    let key = key_str(&property, key_scratch);
                    let method = self.resolve_method_property(&object, key)?;
                    if method.is_null() || method.is_undefined() {
                        self.stack.push(JSValue::undefined());
                    } else {
                        let result = self.call(method, object, args)?;
                        self.stack.push(result);
                    }
                }
            }
            Opcode::CallMethodArray => {
                let arguments = self.pop()?;
                let Some(arguments) = arguments.as_object() else {
                    return Err(JSError::TypeError(
                        "CallMethodArray: arguments are not an array".to_string(),
                    ));
                };
                let length = arguments.borrow().get("length").to_number() as usize;
                let args = (0..length)
                    .map(|index| arguments.borrow().get_index(index))
                    .collect();
                let property = self.pop()?;
                let object = self.pop()?;
                let key = key_str(&property, key_scratch);
                let method = self.resolve_method_property(&object, key)?;
                if method.is_undefined() || method.is_null() {
                    return Err(JSError::TypeError(format!(
                        "spread call property '{key}' is not callable (found {})",
                        method.type_of()
                    )));
                }
                let result = self.call(method, object, args)?;
                self.stack.push(result);
            }
            Opcode::CallMethod(arg_count) => {
                // スタック: ..., object, property, arg1, arg2, ..., argN
                // まず引数を取り出す
                let mut args = Vec::with_capacity(*arg_count);

                for _ in 0..*arg_count {
                    args.push(self.pop()?);
                }

                args.reverse();

                // 次に property と object を取り出す
                let property = self.pop()?;
                let object = self.pop()?;

                let key = key_str(&property, key_scratch);

                let method = match object.kind() {
                    JsValueKind::Object => {
                        let obj_ref = object.as_object().unwrap();
                        let own_property = obj_ref.borrow().get_property_descriptor(key);
                        if let Some(property) = own_property {
                            if let Some(getter) = property.getter {
                                self.call(getter, object.clone(), Vec::new())?
                            } else {
                                property.value
                            }
                        } else if let Some(property) = inherited_property_descriptor(&obj_ref, key)
                        {
                            if let Some(getter) = property.getter {
                                self.call(getter, object.clone(), Vec::new())?
                            } else {
                                property.value
                            }
                        } else {
                            // If this is a callable object (has __call__), walk up the
                            // prototype.__proto__.constructor chain to find inherited
                            // static methods. This handles mixin-created classes where
                            // Object.setPrototypeOf wasn't called between the constructor
                            // and its parent (e.g. LitElement mixins).
                            let mut found_prop: Option<crate::value::jsobject::Property> = None;
                            if obj_ref.borrow().get("__call__").is_callable() {
                                let mut current = obj_ref.borrow().get("prototype");
                                while found_prop.is_none() {
                                    let Some(proto_obj) = current.as_object() else {
                                        break;
                                    };
                                    let Some(next_proto) = proto_obj.borrow().get_prototype()
                                    else {
                                        break;
                                    };
                                    let next_rc = Rc::clone(&next_proto);
                                    let parent_ctor_val = next_proto.borrow().get("constructor");
                                    let Some(parent_ctor) = parent_ctor_val.as_object() else {
                                        current = JSValue::from_object(Rc::clone(&next_rc));
                                        continue;
                                    };
                                    found_prop = inherited_property_descriptor(&parent_ctor, key);
                                    if found_prop.is_none() {
                                        current = JSValue::from_object(Rc::clone(&next_rc));
                                    }
                                }
                            }
                            if let Some(property) = found_prop {
                                if let Some(getter) = property.getter {
                                    self.call(getter, object.clone(), Vec::new())?
                                } else {
                                    property.value
                                }
                            } else {
                                let host_getter = obj_ref
                                    .borrow()
                                    .get(crate::value::jsobject::HOST_GET_PROPERTY);
                                if host_getter.is_callable() && !host_getter.is_object() {
                                    self.call(
                                        host_getter,
                                        object.clone(),
                                        vec![JSValue::from_string(key.to_string())],
                                    )?
                                } else {
                                    self.object_fallback_property(&obj_ref, key)
                                }
                            }
                        }
                    }
                    JsValueKind::Function
                    | JsValueKind::ArrowFunction
                    | JsValueKind::BoundFunction
                    | JsValueKind::NativeFunction => {
                        let object_clone = object.clone();
                        let callable_obj = self.user_function_object(&object);
                        if let Some(callable_obj) = callable_obj {
                            let descriptor = callable_obj.borrow().get_property_descriptor(key);
                            if let Some(prop) = &descriptor {
                                if let Some(getter) = prop.getter.clone() {
                                    self.call(getter, object_clone, Vec::new())?
                                } else {
                                    prop.value.clone()
                                }
                            } else if let Some(prop) =
                                inherited_property_descriptor(&callable_obj, key)
                            {
                                if let Some(getter) = prop.getter {
                                    self.call(getter, object_clone, Vec::new())?
                                } else {
                                    prop.value
                                }
                            } else {
                                self.function_prototype.borrow().get(key)
                            }
                        } else {
                            self.function_prototype.borrow().get(key)
                        }
                    }
                    JsValueKind::String => self.string_prototype.borrow().get(key),
                    JsValueKind::Number => self.number_prototype.borrow().get(key),
                    _ => {
                        let stack = self
                            .frames
                            .iter()
                            .filter_map(|frame| {
                                frame.function_name.as_ref().map(FunctionName::as_str)
                            })
                            .collect::<Vec<_>>()
                            .join(" -> ");
                        let stack = if stack.is_empty() {
                            String::new()
                        } else {
                            format!(" (JS stack: {stack})")
                        };
                        return Err(JSError::TypeError(format!(
                            "cannot call property '{key}' on {} receiver{stack} (pc={})",
                            object.type_of(),
                            self.current_pc,
                        )));
                    }
                };

                if !(method.is_callable() || method.is_object()) {
                    let stack = self
                        .frames
                        .iter()
                        .filter_map(|frame| frame.function_name.as_ref().map(FunctionName::as_str))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    let keys = object
                        .as_object()
                        .map(|object| {
                            let keys = object.borrow().keys();
                            keys.into_iter().take(24).collect::<Vec<_>>().join(",")
                        })
                        .unwrap_or_default();
                    return Err(JSError::TypeError(format!(
                        "property '{key}' is not callable (found {}, JS stack: {stack}, pc={}, keys=[{keys}])",
                        method.type_of(),
                        self.current_pc,
                    )));
                }

                let result = self.call(method, object, args)?;

                self.stack.push(result);
            }
            Opcode::Construct(arg_count, constructor_name) => {
                let mut args = Vec::with_capacity(*arg_count);
                for _ in 0..*arg_count {
                    args.push(self.pop()?);
                }
                args.reverse();

                let constructor = self.pop()?;
                let result =
                    self.construct_value(constructor, args, constructor_name.as_deref())?;
                self.stack.push(result);
            }
            Opcode::ConstructArray(constructor_name) => {
                let args_value = self.pop()?;
                let args = match args_value.as_object() {
                    Some(object) => {
                        let len = object.borrow().get("length").as_number().unwrap_or(0.0) as usize;
                        let mut args = Vec::with_capacity(len);
                        for index in 0..len {
                            args.push(object.borrow().get(&index.to_string()));
                        }
                        args
                    }
                    None => {
                        return Err(JSError::TypeError(
                            "spread arguments must be an array".to_string(),
                        ));
                    }
                };
                let constructor = self.pop()?;
                let result =
                    self.construct_value(constructor, args, constructor_name.as_deref())?;
                self.stack.push(result);
            }

            // 動的インポート: import(specifier) -> 解決済みPromise（空モジュール）をプッシュ
            Opcode::DynamicImport(_arg_count) => {
                let _specifier = self.pop()?;
                // 空モジュールオブジェクトで解決済みPromiseを作成
                let object_proto = self
                    .global_object
                    .borrow()
                    .get("Object")
                    .as_object()
                    .and_then(|ctor| ctor.borrow().get("prototype").as_object());
                let empty_module = JSValue::from_object(Rc::new(RefCell::new(
                    crate::value::jsobject::JSObject::with_prototype(object_proto),
                )));
                let promise = crate::builtins::promise::promise_resolve_static(
                    self,
                    vec![JSValue::undefined(), empty_module],
                )?;
                self.stack.push(promise);
            }

            // その他
            Opcode::Typeof => {
                let value = self.pop()?;
                self.stack.push(JSValue::from_str(value.type_of()));
            }
            Opcode::Void => {
                self.pop()?;
                self.stack.push(JSValue::undefined());
            }

            // 制御フロー
            Opcode::Jump(offset) => {
                return Ok(ControlFlow::Jump(*offset));
            }
            Opcode::JumpIfFalse(offset) => {
                let condition = self.pop()?;
                // 数値の高速経路: ループ条件の真偽判定で毎回実行されるため、
                // to_boolean の多段判定を経由しない（0 と NaN のみ偽）。
                if condition.is_number() {
                    let n = condition.as_number().unwrap();
                    return Ok(if n != 0.0 && !n.is_nan() {
                        ControlFlow::Continue
                    } else {
                        ControlFlow::Jump(*offset)
                    });
                }
                if !condition.to_boolean() {
                    return Ok(ControlFlow::Jump(*offset));
                } else {
                    return Ok(ControlFlow::Continue);
                }
            }
            Opcode::Enumerate => {
                let value = self.pop()?;
                let keys = match value.kind() {
                    JsValueKind::Object => value
                        .as_object()
                        .unwrap()
                        .borrow()
                        .enumerable_keys()
                        .into_iter()
                        .map(JSValue::from_string)
                        .collect(),
                    JsValueKind::Null | JsValueKind::Undefined => Vec::new(),
                    _ => Vec::new(),
                };
                self.stack.push(self.array_from_values(keys));
            }
            Opcode::GetIterator => {
                let value = self.pop()?;
                let iterator = self.get_iterator(value)?;
                self.stack.push(iterator);
            }
            Opcode::GetAsyncIterator => {
                let value = self.pop()?;
                let iterator = self.get_async_iterator(value)?;
                self.stack.push(iterator);
            }
            Opcode::MakeGeneratorIterator => {
                let values = self.pop()?;
                self.stack.push(generator_iterator(values));
            }
            Opcode::IteratorNext(exit_target) => {
                let iterator = self.pop()?;
                let Some(iterator_object) = iterator.as_object() else {
                    return Err(JSError::TypeError("iterator is not an object".into()));
                };
                if let Some(value) = indexed_iterator_step(&iterator_object)?.or(
                    crate::builtins::collection::iterator_step(self, &iterator_object)?,
                ) {
                    let Some(value) = value else {
                        return Ok(ControlFlow::Jump(*exit_target));
                    };
                    self.stack.push(value);
                    return Ok(ControlFlow::Continue);
                }
                let next = iterator_object.borrow().get("next");
                let result = self.call(next, iterator.clone(), Vec::new())?;
                let Some(result) = result.as_object() else {
                    return Err(JSError::TypeError(
                        "iterator result is not an object".into(),
                    ));
                };
                if result.borrow().get("done").to_boolean() {
                    return Ok(ControlFlow::Jump(*exit_target));
                }
                self.stack.push(result.borrow().get("value"));
            }
            Opcode::AsyncIteratorNext(exit_target) => {
                let iterator = self.pop()?;
                let Some(iterator_object) = iterator.as_object() else {
                    return Err(JSError::TypeError("async iterator is not an object".into()));
                };
                let next = iterator_object.borrow().get("next");
                let result = self.call(next, iterator.clone(), Vec::new())?;
                let result = crate::builtins::promise::await_value(
                    self,
                    vec![JSValue::undefined(), result],
                )?;
                if crate::builtins::promise::is_pending_promise(&result) {
                    return Err(JSError::InternalError(
                        "for-await iterator step is waiting on an unresolved promise".into(),
                    ));
                }
                let Some(result) = result.as_object() else {
                    return Err(JSError::TypeError(
                        "async iterator next() did not resolve to an object".into(),
                    ));
                };
                if result.borrow().get("done").to_boolean() {
                    return Ok(ControlFlow::Jump(*exit_target));
                }
                let value = result.borrow().get("value");
                let value =
                    crate::builtins::promise::await_value(self, vec![JSValue::undefined(), value])?;
                if crate::builtins::promise::is_pending_promise(&value) {
                    return Err(JSError::InternalError(
                        "for-await iterator value is waiting on an unresolved promise".into(),
                    ));
                }
                self.stack.push(value);
            }
            Opcode::JumpIfTrue(offset) => {
                let condition = self.pop()?;
                if condition.is_number() {
                    // 数値の高速経路（JumpIfFalse と同じ理由）。
                    let n = condition.as_number().unwrap();
                    return Ok(if n != 0.0 && !n.is_nan() {
                        ControlFlow::Jump(*offset)
                    } else {
                        ControlFlow::Continue
                    });
                }
                if condition.to_boolean() {
                    return Ok(ControlFlow::Jump(*offset));
                } else {
                    return Ok(ControlFlow::Continue);
                }
            }
            Opcode::JumpIfNotNullish(offset) => {
                let condition = self.pop()?;
                if !(condition.is_null() || condition.is_undefined()) {
                    return Ok(ControlFlow::Jump(*offset));
                } else {
                    return Ok(ControlFlow::Continue);
                }
            }
            Opcode::PushTry {
                catch_target,
                finally_target,
            } => {
                return Ok(ControlFlow::PushTry {
                    catch_target: *catch_target,
                    finally_target: *finally_target,
                });
            }
            Opcode::PopTry => return Ok(ControlFlow::PopTry),
            Opcode::BeginFinally => return Ok(ControlFlow::BeginFinally),
            Opcode::EndFinally => return Ok(ControlFlow::EndFinally),
            Opcode::Throw => return Err(JSError::Thrown(self.pop()?)),
            Opcode::Return => {
                let value = self.pop()?;
                return Ok(ControlFlow::Return(value));
            }
        }

        Ok(ControlFlow::Continue)
    }

    fn with_call_frame(
        &mut self,
        env: Environment,
        this: JSValue,
        new_target: JSValue,
        func: Rc<BytecodeChunk>,
        function_name: Option<FunctionName>,
    ) -> JSResult<JSValue> {
        let old_stack = std::mem::take(&mut self.stack);
        self.frames
            .push(CallFrame::new(env, this, new_target, function_name));
        self.current_frame_mut().this_initialized = !func.derived_constructor;
        // 各関数呼び出しは自身のバイトコード先頭から実行を開始するため、
        // 呼び出し元の execute ループで残っていた current_pc をリセットする。
        self.current_pc = 0;
        let result = self.execute(&func, None).and_then(|value| {
            let frame = self.current_frame();
            if !func.derived_constructor || value.is_object() || value.is_callable() {
                Ok(value)
            } else if !value.is_undefined() {
                Err(JSError::TypeError(
                    "Derived constructor returned a primitive".into(),
                ))
            } else if !frame.this_initialized {
                Err(JSError::ReferenceError(
                    "Derived constructor must call super()".into(),
                ))
            } else {
                Ok(frame.this.clone())
            }
        });

        if let Some(frame) = self.frames.pop() {
            let env = frame.env.clone();
            drop(frame);
            self.stack = old_stack;
            self.reclaim_exited_scope(&env);
        } else {
            self.stack = old_stack;
        }

        result
    }

    /// 現在の CallFrame を返す
    pub(crate) fn current_frame(&self) -> &CallFrame {
        self.frames.last().expect("no call frame")
    }

    fn current_frame_mut(&mut self) -> &mut CallFrame {
        self.frames.last_mut().expect("no call frame")
    }

    /// 現在の [[Construct]] newTarget を返す（ネイティブコンストラクタ用）。
    pub fn current_new_target(&self) -> JSValue {
        self.construct_new_target.clone()
    }

    /// 現在の Environment を返す
    pub(crate) fn current_env(&self) -> Rc<RefCell<Environment>> {
        self.current_frame().env.clone()
    }

    pub(crate) fn formatted_js_stack(&self) -> String {
        self.frames
            .iter()
            .filter_map(|frame| frame.function_name.as_ref().map(FunctionName::as_str))
            .collect::<Vec<_>>()
            .join(" -> ")
    }

    /// スタックから値をポップ
    fn pop(&mut self) -> JSResult<JSValue> {
        self.stack
            .pop()
            .ok_or_else(|| JSError::InternalError("Stack underflow".to_string()))
    }

    /// Sets `target[key] = value` honouring accessors, writability and the
    /// prototype chain. Host-provided `Reflect.set` routes through this so it
    /// behaves like the engine's own property writes.
    pub fn set_property(&mut self, target: &JSValue, key: JSValue, value: JSValue) -> JSResult<()> {
        let mut key_scratch = String::new();
        self.set_object_property(target, key, value, &mut key_scratch, false)
    }

    fn set_object_property(
        &mut self,
        object: &JSValue,
        key: JSValue,
        value: JSValue,
        key_scratch: &mut String,
        strict: bool,
    ) -> JSResult<()> {
        let key_string = key_str(&key, key_scratch);
        let key_index = crate::value::jsobject::canonical_array_index(key_string);
        let object_ref = match object.kind() {
            JsValueKind::Object => Some(object.as_object().unwrap()),
            JsValueKind::Function
            | JsValueKind::ArrowFunction
            | JsValueKind::BoundFunction
            | JsValueKind::NativeFunction => self.ensure_callable_object(object),
            _ => None,
        };
        let Some(object_ref) = object_ref else {
            let stack = self
                .frames
                .iter()
                .filter_map(|frame| frame.function_name.as_ref().map(FunctionName::as_str))
                .collect::<Vec<_>>()
                .join(" -> ");
            let stack = if stack.is_empty() {
                String::new()
            } else {
                format!(" (JS stack: {stack})")
            };
            return Err(JSError::TypeError(format!(
                "Cannot set property '{key_string}' on {}{stack}",
                object.type_of()
            )));
        };
        // 自身とプロトタイプチェーンを 1 パスで見る。own でも継承でも、
        // 書き込み先は `set_str`（既存キーの更新 / なければ own を追加）で同じ。
        let existing = object_ref.borrow().lookup_property_descriptor(key_string);
        if let Some(property) = existing {
            if let Some(setter) = property.setter {
                self.call(setter, object.clone(), vec![value])?;
                return Ok(());
            }
            if property.getter.is_some() || !property.writable {
                if strict {
                    return Err(JSError::TypeError(format!(
                        "Cannot assign to read-only property '{key_string}'"
                    )));
                }
                return Ok(());
            }
        }

        let host_setter = object_ref
            .borrow()
            .get(crate::value::jsobject::HOST_SET_PROPERTY);
        if host_setter.is_callable() && !host_setter.is_object() {
            self.call(host_setter, object.clone(), vec![key, value])?;
            return Ok(());
        }

        if key_string == "length" && object_ref.borrow().is_array() {
            if !object_ref.borrow_mut().set_str(key_string, value) {
                return Err(JSError::RangeError("Invalid array length".to_string()));
            }
        } else if !object_ref.borrow_mut().set_str(key_string, value) && strict {
            return Err(JSError::TypeError(format!(
                "Cannot set property '{key_string}'"
            )));
        }
        update_array_length_after_index_write(&object_ref, key_index);
        Ok(())
    }

    pub(crate) fn resolve_method_property(
        &mut self,
        object: &JSValue,
        key: &str,
    ) -> JSResult<JSValue> {
        match object.kind() {
            JsValueKind::Object => {
                let obj_ref = object.as_object().unwrap();
                let own_property = obj_ref.borrow().get_property_descriptor(key);
                if let Some(property) = own_property {
                    if let Some(getter) = property.getter {
                        self.call(getter, object.clone(), Vec::new())
                    } else {
                        Ok(property.value)
                    }
                } else if let Some(property) = inherited_property_descriptor(&obj_ref, key) {
                    if let Some(getter) = property.getter {
                        self.call(getter, object.clone(), Vec::new())
                    } else {
                        Ok(property.value)
                    }
                } else {
                    let host_getter = obj_ref
                        .borrow()
                        .get(crate::value::jsobject::HOST_GET_PROPERTY);
                    if host_getter.is_callable() && !host_getter.is_object() {
                        self.call(
                            host_getter,
                            object.clone(),
                            vec![JSValue::from_string(key.to_string())],
                        )
                    } else {
                        Ok(self.object_fallback_property(&obj_ref, key))
                    }
                }
            }
            JsValueKind::Function
            | JsValueKind::ArrowFunction
            | JsValueKind::BoundFunction
            | JsValueKind::NativeFunction => {
                if let Some(object_rc) = self.user_function_object(object) {
                    if let Some(descriptor) = object_rc.borrow().get_property_descriptor(key) {
                        if let Some(getter) = descriptor.getter {
                            return self.call(getter, object.clone(), Vec::new());
                        } else {
                            return Ok(descriptor.value);
                        }
                    } else if let Some(prop) = inherited_property_descriptor(&object_rc, key) {
                        if let Some(getter) = prop.getter {
                            return self.call(getter, object.clone(), Vec::new());
                        } else {
                            return Ok(prop.value);
                        }
                    } else {
                        let val = object_rc.borrow().get(key);
                        if !val.is_undefined() {
                            return Ok(val);
                        }
                    }
                }
                Ok(self.function_prototype.borrow().get(key))
            }
            JsValueKind::String => Ok(self.string_prototype.borrow().get(key)),
            JsValueKind::Number => Ok(self.number_prototype.borrow().get(key)),
            _ => Ok(JSValue::undefined()),
        }
    }

    fn object_fallback_property(&mut self, object: &Rc<RefCell<JSObject>>, key: &str) -> JSValue {
        let mut callable = object.borrow().get("__call__");
        let is_callable =
            !callable.is_undefined() || !object.borrow().get("__construct__").is_undefined();
        if is_callable {
            while let Some(bound) = callable.as_bound_function() {
                callable = (*bound.target).clone();
            }
            if let Some(properties) = self.user_function_object(&callable) {
                let value = properties.borrow().get(key);
                if !value.is_undefined() {
                    return value;
                }
            }
            self.function_prototype.borrow().get(key)
        } else if object.borrow().has_explicit_prototype()
            && object.borrow().get_prototype().is_none()
        {
            JSValue::undefined()
        } else {
            // Arrays created through raw `JSArray::to_object()` (e.g. by host
            // APIs that build them without a VM) never get a prototype link.
            // Fall back to Array.prototype for anything marked as a pixi array
            // so `.map`/`.forEach`/&c. still resolve.
            if object.borrow().is_array()
                && let Some(array_constructor) =
                    self.global_object.borrow().get("Array").as_object()
                && let Some(array_prototype) =
                    array_constructor.borrow().get("prototype").as_object()
            {
                let value = array_prototype.borrow().get(key);
                if !value.is_undefined() {
                    return value;
                }
            }
            self.object_prototype.borrow().get(key)
        }
    }

    /// Constructs a value using the same semantics as the `Construct` opcode,
    /// given an already-materialised argument list (used for spread `new`).
    fn construct_value(
        &mut self,
        constructor: JSValue,
        args: Vec<JSValue>,
        constructor_name: Option<&str>,
    ) -> JSResult<JSValue> {
        self.construct_with_new_target(constructor, args, None, constructor_name)
    }

    pub(crate) fn construct_with_new_target(
        &mut self,
        constructor: JSValue,
        args: Vec<JSValue>,
        explicit_new_target: Option<JSValue>,
        constructor_name: Option<&str>,
    ) -> JSResult<JSValue> {
        self.construct_inner(
            constructor,
            args,
            explicit_new_target,
            constructor_name,
            None,
        )
    }

    fn construct_inner(
        &mut self,
        constructor: JSValue,
        mut args: Vec<JSValue>,
        explicit_new_target: Option<JSValue>,
        constructor_name: Option<&str>,
        receiver: Option<JSValue>,
    ) -> JSResult<JSValue> {
        let new_target = explicit_new_target
            .as_ref()
            .cloned()
            .unwrap_or_else(|| constructor.clone());
        let mut constructor_target = constructor.clone();
        while let Some(bound) = constructor_target.as_bound_function() {
            let mut combined = bound.bound_args.clone();
            combined.extend(args);
            args = combined;
            constructor_target = (*bound.target).clone();
        }
        let direct_prototype = match constructor_target.kind() {
            JsValueKind::Function => self
                .user_function_object(&constructor_target)
                .and_then(|properties| properties.borrow().get("prototype").as_object()),
            JsValueKind::Object => constructor_target
                .as_object()
                .and_then(|object| object.borrow().get("prototype").as_object()),
            _ => None,
        };
        let mut callable = match constructor_target.kind() {
            JsValueKind::Object => {
                let object = constructor_target.as_object().unwrap();
                let mut callable = object.borrow().get("__construct__");
                if callable.is_undefined() {
                    let call = object.borrow().get("__call__");
                    if matches!(
                        call.kind(),
                        JsValueKind::Function | JsValueKind::BoundFunction
                    ) {
                        callable = call;
                    } else {
                        let keys = object.borrow().keys();
                        let name = constructor_name
                            .map(|name| format!(" '{name}'"))
                            .unwrap_or_default();
                        return Err(JSError::TypeError(format!(
                            "object{name} is not a constructor (own properties: {keys:?})"
                        )));
                    }
                }
                callable
            }
            JsValueKind::Undefined
            | JsValueKind::Null
            | JsValueKind::Boolean
            | JsValueKind::Number
            | JsValueKind::String => {
                let name = constructor_name
                    .map(|name| format!(" '{name}'"))
                    .unwrap_or_default();
                #[cfg(debug_assertions)]
                eprintln!(
                    "[debug not-constructor]{name} stack={:?}",
                    self.frames
                        .iter()
                        .map(|frame| frame
                            .function_name
                            .as_ref()
                            .map(|name| name.as_str())
                            .unwrap_or_default())
                        .collect::<Vec<_>>()
                );
                return Err(JSError::TypeError(format!(
                    "value{name} is not a constructor (found {})",
                    constructor.type_of()
                )));
            }
            _ => constructor_target.clone(),
        };
        while let Some(bound) = callable.as_bound_function() {
            let mut combined = bound.bound_args.clone();
            combined.extend(args);
            args = combined;
            callable = (*bound.target).clone();
        }
        if callable.is_arrow_function() {
            return Err(JSError::TypeError(
                "arrow function is not a constructor".to_string(),
            ));
        }
        let new_target_prototype = explicit_new_target
            .as_ref()
            .filter(|nt| !nt.strict_equals(&constructor))
            .map(|nt| self.resolve_method_property(nt, "prototype"))
            .transpose()?
            .and_then(|proto| proto.as_object());
        let callable_prototype = self
            .user_function_object(&callable)
            .and_then(|properties| properties.borrow().get("prototype").as_object());
        let prototype = new_target_prototype
            .or(callable_prototype)
            .or(direct_prototype)
            .or_else(|| Some(Rc::clone(&self.object_prototype)));
        let this = receiver.unwrap_or_else(|| {
            JSValue::from_object(Rc::new(RefCell::new(JSObject::with_prototype(prototype))))
        });
        let previous_new_target =
            std::mem::replace(&mut self.construct_new_target, new_target.clone());
        let result = self.call_with_new_target(callable, this.clone(), args, new_target);
        self.construct_new_target = previous_new_target;
        let result = result?;
        Ok(match result.kind() {
            JsValueKind::Object
            | JsValueKind::Function
            | JsValueKind::ArrowFunction
            | JsValueKind::NativeFunction
            | JsValueKind::BoundFunction => result,
            _ => this,
        })
    }

    /// Calls a function (native / JS / bound function).
    ///
    /// Exposed so the host can invoke a JS function directly.
    pub fn call(
        &mut self,
        callee: JSValue,
        this: JSValue,
        args: Vec<JSValue>,
    ) -> JSResult<JSValue> {
        self.call_with_new_target(callee, this, args, JSValue::undefined())
    }

    pub fn call_with_new_target(
        &mut self,
        callee: JSValue,
        this: JSValue,
        args: Vec<JSValue>,
        new_target: JSValue,
    ) -> JSResult<JSValue> {
        const MAX_CALL_DEPTH: usize = 256;
        if self.frames.len() >= MAX_CALL_DEPTH {
            let stack = self
                .frames
                .iter()
                .rev()
                .take(32)
                .rev()
                .map(|frame| {
                    frame
                        .function_name
                        .as_ref()
                        .map(FunctionName::as_str)
                        .unwrap_or_else(|| "<anonymous>".to_string())
                })
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(JSError::RangeError(format!(
                "Maximum call stack size exceeded (JS stack: {stack})"
            )));
        }
        let callee_clone = callee.clone();

        match callee.kind() {
            JsValueKind::BoundFunction => {
                let bound = callee.as_bound_function().unwrap();
                let mut all = bound.bound_args.clone();

                all.extend(args);

                self.call_with_new_target(
                    bound.target.as_ref().clone(),
                    bound.bound_this.clone(),
                    all,
                    new_target,
                )
            }

            JsValueKind::NativeFunction => {
                let f = callee.as_native_function().unwrap();
                let real_arg_count = args.len();
                let mut all = vec![this];

                all.extend(args);
                let previous_count = self.native_arg_count.replace(real_arg_count);
                let previous_new_target =
                    std::mem::replace(&mut self.construct_new_target, new_target);
                let result = f(self, all);
                self.construct_new_target = previous_new_target;
                self.native_arg_count = previous_count;
                result
            }

            JsValueKind::Function => {
                let FunctionData {
                    chunk,
                    params,
                    env,
                    name,
                    identity: _,
                } = callee.as_function().unwrap();
                if chunk.class_constructor && new_target.is_undefined() {
                    return Err(JSError::TypeError("Class constructor requires new".into()));
                }
                // 関数名は String 化せず、インターニングテーブル + ID のまま保持し
                // スタックトレース整形時にのみ解決する（呼び出しごとのアロケーションを排除）
                let func_name = name.map(|id| FunctionName::new(Rc::clone(&chunk.intern), id));
                let env = self.create_function_env(
                    chunk,
                    callee_clone,
                    env.clone(),
                    params,
                    args,
                    *name,
                    chunk.uses_arguments,
                    new_target.clone(),
                )?;

                self.with_call_frame(env, this, new_target, chunk.clone(), func_name)
            }

            JsValueKind::ArrowFunction => {
                let ArrowFunctionData {
                    chunk,
                    params,
                    env,
                    lexical_this,
                    lexical_new_target,
                    identity: _,
                } = callee.as_arrow_function().unwrap();
                let env = self.create_function_env(
                    chunk,
                    callee_clone,
                    env.clone(),
                    params,
                    args,
                    None,
                    false,
                    lexical_new_target
                        .clone()
                        .unwrap_or_else(|| new_target.clone()),
                )?;
                let this = lexical_this.clone().unwrap_or(this);
                self.with_call_frame(
                    env,
                    this,
                    lexical_new_target.clone().unwrap_or(new_target),
                    chunk.clone(),
                    None,
                )
            }

            JsValueKind::Object => {
                let object = callee.as_object().unwrap();
                let callable = object.borrow().get("__call__");
                if matches!(callable.kind(), JsValueKind::Undefined) {
                    let stack = self
                        .frames
                        .iter()
                        .filter_map(|frame| frame.function_name.as_ref().map(FunctionName::as_str))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    let prototype_keys = object
                        .borrow()
                        .get_prototype()
                        .map(|prototype| prototype.borrow().keys())
                        .unwrap_or_default();
                    return Err(JSError::TypeError(format!(
                        "object is not callable; keys={:?}; prototype keys={prototype_keys:?}; JS stack: {stack}",
                        object.borrow().keys(),
                    )));
                }
                self.call_with_new_target(callable, this, args, new_target)
            }

            _ => {
                let stack = self
                    .frames
                    .iter()
                    .filter_map(|frame| frame.function_name.as_ref().map(FunctionName::as_str))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                Err(JSError::TypeError(format!(
                    "{} is not callable (JS stack: {stack})",
                    callee.to_console_string()
                )))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_function_env(
        &self,
        chunk: &BytecodeChunk,
        func: JSValue,
        captured_env: Option<Rc<RefCell<Environment>>>,
        params: &[FunctionParam],
        mut args: Vec<JSValue>,
        name: Option<NameId>,
        bind_arguments: bool,
        new_target: JSValue,
    ) -> JSResult<Environment> {
        let outer = captured_env.unwrap_or_else(|| self.current_env());

        let env = Environment::with_outer(outer);

        // The compiler resolves `new.target` through this private lexical
        // binding; arrow functions receive the value captured at creation.
        let id = chunk.intern.borrow_mut().intern("__pixi_new_target")?;
        env.define(id, new_target);

        if let Some(name_id) = name {
            env.define(name_id, func);
        }

        if bind_arguments {
            let id = chunk.intern.borrow_mut().intern("arguments")?;
            env.define(id, self.array_from_values(args.clone()));
        }

        for (index, parameter) in params.iter().enumerate() {
            match *parameter {
                FunctionParam::Rest(id) => {
                    // Rest は常に最後のパラメータ（パーサが保証）なので、
                    // 末尾をコピーせず split_off で移動する
                    let rest = args.split_off(index.min(args.len()));
                    env.define(id, self.array_from_values(rest));
                    break;
                }
                FunctionParam::Positional(id) => {
                    env.define(id, args.get(index).cloned().unwrap_or(JSValue::undefined()));
                }
            }
        }

        Ok(env)
    }

    fn add_op(&mut self) -> JSResult<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        // 数値どうしの高速経路: NaN-boxing では双方とも即値ビット列なので、
        // 1 回の判定で確定し、to_primitive / kind() / to_number の多段判定を回避する。
        if a.is_number() && b.is_number() {
            let result = a.as_number().unwrap() + b.as_number().unwrap();
            self.stack.push(JSValue::from_number(result));
            return Ok(());
        }
        let a = self.to_primitive(a, PrimitiveHint::Default)?;
        let b = self.to_primitive(b, PrimitiveHint::Default)?;
        let result = match (a.kind(), b.kind()) {
            (JsValueKind::String, _) => {
                let a = a.as_string().unwrap();
                if let Some(b) = b.as_string() {
                    // 両辺とも文字列: ちょうど良い容量で 1 回のアロケーション
                    let mut output = String::with_capacity(a.len() + b.len());
                    output.push_str(a);
                    output.push_str(b);
                    JSValue::from_string(output)
                } else {
                    // b の文字列化は 1 回だけ行い、a を先頭へ挿入（format! の二重確保を回避）
                    let mut output = b.to_console_string();
                    output.insert_str(0, a);
                    JSValue::from_string(output)
                }
            }
            (_, JsValueKind::String) => {
                let b = b.as_string().unwrap();
                if let Some(a) = a.as_string() {
                    let mut output = String::with_capacity(a.len() + b.len());
                    output.push_str(a);
                    output.push_str(b);
                    JSValue::from_string(output)
                } else {
                    let mut output = a.to_console_string();
                    output.push_str(b);
                    JSValue::from_string(output)
                }
            }
            (JsValueKind::BigInt, JsValueKind::BigInt) => {
                let a = a.as_bigint().unwrap();
                let b = b.as_bigint().unwrap();
                JSValue::from_bigint(a + b)
            }
            (JsValueKind::BigInt, _) | (_, JsValueKind::BigInt) => {
                return Err(JSError::TypeError(
                    "Cannot mix BigInt and other types".into(),
                ));
            }
            _ => JSValue::from_number(a.to_number() + b.to_number()),
        };
        self.stack.push(result);
        Ok(())
    }

    pub(crate) fn to_string_value(&mut self, value: JSValue) -> JSResult<String> {
        Ok(self
            .to_primitive(value, PrimitiveHint::String)?
            .to_console_string())
    }

    pub(crate) fn to_number_value(&mut self, value: JSValue) -> JSResult<f64> {
        Ok(self.to_primitive(value, PrimitiveHint::Number)?.to_number())
    }

    /// ToObject (ES §7.3.2)。
    ///
    /// プリミティブは対応するラッパーオブジェクトへ変換する。各ラッパーは
    /// 正しい組み込み prototype（`String.prototype` など）を持ち、`String` に
    /// 対しては `length` とインデックスキーの own property も合成する。
    pub fn to_object(&mut self, value: JSValue) -> JSResult<Rc<RefCell<JSObject>>> {
        match value.kind() {
            JsValueKind::Object => Ok(value.as_object().unwrap()),
            JsValueKind::Function | JsValueKind::ArrowFunction => self
                .user_function_object(&value)
                .or_else(|| {
                    // 呼ばれる前の関数にも最低限のオブジェクト表現を用意する
                    self.ensure_callable_object(&value)
                })
                .ok_or_else(|| JSError::TypeError("cannot convert function to object".to_string())),
            JsValueKind::NativeFunction | JsValueKind::BoundFunction => {
                // ネイティブ/バインド関数は Function.prototype を prototype とする空オブジェクト。
                // 実体を持たないため own property は持たない（getOwnPropertyDescriptor は undefined を返す）。
                Ok(Rc::new(RefCell::new(JSObject::with_prototype(Some(
                    Rc::clone(&self.function_prototype),
                )))))
            }
            JsValueKind::String => {
                let text = value.to_console_string();
                let mut object = JSObject::with_prototype(Some(Rc::clone(&self.string_prototype)));
                // length とインデックス要素は仕様上 non-writable / non-enumerable / non-configurable
                let indexed = Property {
                    value: JSValue::undefined(),
                    enumerable: false,
                    writable: false,
                    configurable: false,
                    getter: None,
                    setter: None,
                };
                let length = Property {
                    value: JSValue::from_number(text.encode_utf16().count() as f64),
                    ..indexed.clone()
                };
                object.define_property("length".to_string(), length);
                for (index, unit) in text.encode_utf16().enumerate() {
                    let character = Property {
                        value: JSValue::from_string(String::from_utf16_lossy(&[unit])),
                        ..indexed.clone()
                    };
                    object.define_property(index.to_string(), character);
                }
                Ok(Rc::new(RefCell::new(object)))
            }
            JsValueKind::Number => Ok(Rc::new(RefCell::new(JSObject::with_prototype(Some(
                Rc::clone(&self.number_prototype),
            ))))),
            // Boolean / BigInt / Symbol（文字列表現）: 現状専用 prototype がないため Object.prototype を使う
            JsValueKind::Boolean | JsValueKind::BigInt => Ok(Rc::new(RefCell::new(
                JSObject::with_prototype(Some(Rc::clone(&self.object_prototype))),
            ))),
            JsValueKind::Null | JsValueKind::Undefined => {
                let stack = self.formatted_js_stack();
                let stack = if stack.is_empty() {
                    String::new()
                } else {
                    format!(" (JS stack: {stack})")
                };
                Err(JSError::TypeError(format!(
                    "cannot convert null or undefined to object{stack}"
                )))
            }
        }
    }

    /// ToPropertyKey (ES §7.1.20)。
    ///
    /// エンジン内部では Symbol も `@@...` 接頭辞付き文字列キーで表現されるため、
    /// プリミティブ化した値をそのまま文字列キーへ変換する。オブジェクトは
    /// `@@toPrimitive` / `toString` / `valueOf` を経由する。
    pub(crate) fn to_property_key(&mut self, value: JSValue) -> JSResult<String> {
        let primitive = self.to_primitive(value, PrimitiveHint::Default)?;
        // Symbol 値（@@... 文字列）は ToString と同義
        Ok(primitive.to_console_string())
    }

    pub(crate) fn is_callable(&self, value: &JSValue) -> bool {
        matches!(
            value.kind(),
            JsValueKind::Function
                | JsValueKind::ArrowFunction
                | JsValueKind::NativeFunction
                | JsValueKind::BoundFunction
        ) || matches!(value.kind(), JsValueKind::Object if !matches!(value.as_object().unwrap().borrow().get("__call__").kind(), JsValueKind::Undefined))
    }

    fn to_primitive(&mut self, value: JSValue, hint: PrimitiveHint) -> JSResult<JSValue> {
        if !matches!(
            value.kind(),
            JsValueKind::Object
                | JsValueKind::Function
                | JsValueKind::ArrowFunction
                | JsValueKind::NativeFunction
                | JsValueKind::BoundFunction
        ) {
            return Ok(value);
        }

        let exotic = self.resolve_method_property(&value, "@@toPrimitive")?;
        if !matches!(exotic.kind(), JsValueKind::Undefined) {
            if !self.is_callable(&exotic) {
                return Err(JSError::TypeError(
                    "@@toPrimitive is not callable".to_string(),
                ));
            }
            let result = self.call(
                exotic,
                value.clone(),
                vec![JSValue::from_str(hint.as_str())],
            )?;
            if matches!(
                result.kind(),
                JsValueKind::Object
                    | JsValueKind::Function
                    | JsValueKind::ArrowFunction
                    | JsValueKind::NativeFunction
                    | JsValueKind::BoundFunction
            ) {
                return Err(JSError::TypeError(
                    "@@toPrimitive must return a primitive value".to_string(),
                ));
            }
            return Ok(result);
        }

        let method_names = match hint {
            PrimitiveHint::String => ["toString", "valueOf"],
            PrimitiveHint::Default | PrimitiveHint::Number => ["valueOf", "toString"],
        };
        for name in method_names {
            let method = self.resolve_method_property(&value, name)?;
            if self.is_callable(&method) {
                let result = self.call(method, value.clone(), Vec::new())?;
                if !matches!(
                    result.kind(),
                    JsValueKind::Object
                        | JsValueKind::Function
                        | JsValueKind::ArrowFunction
                        | JsValueKind::NativeFunction
                        | JsValueKind::BoundFunction
                ) {
                    return Ok(result);
                }
            }
        }

        Err(JSError::TypeError(
            "Cannot convert object to primitive value".to_string(),
        ))
    }

    fn binary_arithmetic_op(&mut self, op: ArithmeticOp) -> JSResult<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        // 数値どうしの高速経路（加算と同じ理由）。
        if a.is_number() && b.is_number() {
            let (a, b) = (a.as_number().unwrap(), b.as_number().unwrap());
            let result = match op {
                ArithmeticOp::Sub => a - b,
                ArithmeticOp::Mul => a * b,
                ArithmeticOp::Div => a / b,
                ArithmeticOp::Mod => a % b,
                ArithmeticOp::Power => a.powf(b),
            };
            self.stack.push(JSValue::from_number(result));
            return Ok(());
        }
        let a = self.to_primitive(a, PrimitiveHint::Number)?;
        let b = self.to_primitive(b, PrimitiveHint::Number)?;

        let result = match (a.kind(), b.kind()) {
            (JsValueKind::BigInt, JsValueKind::BigInt) => {
                let a = a.as_bigint().unwrap();
                let b = b.as_bigint().unwrap();

                if matches!(op, ArithmeticOp::Div | ArithmeticOp::Mod) && b == &BigInt::from(0) {
                    return Err(JSError::RangeError("Division by zero".into()));
                }

                JSValue::from_bigint(match op {
                    ArithmeticOp::Sub => a - b,
                    ArithmeticOp::Mul => a * b,
                    ArithmeticOp::Div => a / b,
                    ArithmeticOp::Mod => a % b,
                    ArithmeticOp::Power => {
                        let exponent = b.to_u32().ok_or_else(|| {
                            JSError::RangeError("BigInt exponent must be non-negative".into())
                        })?;
                        a.pow(exponent)
                    }
                })
            }
            (JsValueKind::BigInt, _) | (_, JsValueKind::BigInt) => {
                return Err(JSError::TypeError(
                    "Cannot mix BigInt and other types".into(),
                ));
            }
            _ => {
                let (a, b) = (a.to_number(), b.to_number());
                JSValue::from_number(match op {
                    ArithmeticOp::Sub => a - b,
                    ArithmeticOp::Mul => a * b,
                    ArithmeticOp::Div => a / b,
                    ArithmeticOp::Mod => a % b,
                    ArithmeticOp::Power => a.powf(b),
                })
            }
        };
        self.stack.push(result);
        Ok(())
    }

    /// 比較演算ヘルパー
    fn comparison_op<F>(&mut self, op: F) -> JSResult<()>
    where
        F: FnOnce(&JSValue, &JSValue) -> bool,
    {
        let b = self.pop()?;
        let a = self.pop()?;
        let result = op(&a, &b);
        self.stack.push(JSValue::from_bool(result));
        Ok(())
    }

    /// 数値比較演算ヘルパー
    fn numeric_comparison_op<F>(&mut self, op: F) -> JSResult<()>
    where
        F: FnOnce(std::cmp::Ordering) -> bool,
    {
        let b = self.pop()?;
        let a = self.pop()?;
        // 数値どうしの高速経路（加算と同じ理由）。
        let ordering = if a.is_number() && b.is_number() {
            a.as_number().unwrap().partial_cmp(&b.as_number().unwrap())
        } else {
            let a = self.to_primitive(a, PrimitiveHint::Number)?;
            let b = self.to_primitive(b, PrimitiveHint::Number)?;
            match (a.kind(), b.kind()) {
                (JsValueKind::String, JsValueKind::String) => {
                    Some(a.as_string().unwrap().cmp(b.as_string().unwrap()))
                }
                (JsValueKind::BigInt, JsValueKind::BigInt) => {
                    Some(a.as_bigint().unwrap().cmp(b.as_bigint().unwrap()))
                }
                _ => a.to_number().partial_cmp(&b.to_number()),
            }
        };
        let result = ordering.map(op).unwrap_or(false);
        self.stack.push(JSValue::from_bool(result));
        Ok(())
    }

    /// ビット演算ヘルパー
    fn bitwise_op(&mut self, op: BitwiseOp) -> JSResult<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        // 数値どうしの高速経路: to_primitive / kind() / to_number の多段判定を回避する。
        // ビット演算は ToInt32 変換のみで定義されるため BigInt 系の分岐に入らない。
        if a.is_number() && b.is_number() {
            let (a, b) = (
                to_int32(a.as_number().unwrap()),
                to_int32(b.as_number().unwrap()),
            );
            let result = match op {
                BitwiseOp::And => a & b,
                BitwiseOp::Or => a | b,
                BitwiseOp::Xor => a ^ b,
                BitwiseOp::LeftShift => a << (b & 0x1f),
                BitwiseOp::RightShift => a >> (b & 0x1f),
            } as f64;
            self.stack.push(JSValue::from_number(result));
            return Ok(());
        }
        let a = self.to_primitive(a, PrimitiveHint::Number)?;
        let b = self.to_primitive(b, PrimitiveHint::Number)?;
        let result = match (a.kind(), b.kind()) {
            (JsValueKind::BigInt, JsValueKind::BigInt) => {
                let a = a.as_bigint().unwrap();
                let b = b.as_bigint().unwrap();

                JSValue::from_bigint(match op {
                    BitwiseOp::And => a & b,
                    BitwiseOp::Or => a | b,
                    BitwiseOp::Xor => a ^ b,
                    BitwiseOp::LeftShift | BitwiseOp::RightShift => {
                        let shift = b.to_isize().ok_or_else(|| {
                            JSError::RangeError("BigInt shift count is out of range".into())
                        })?;

                        match (op, shift.is_negative()) {
                            (BitwiseOp::LeftShift, false) | (BitwiseOp::RightShift, true) => {
                                a << shift.unsigned_abs()
                            }
                            _ => a >> shift.unsigned_abs(),
                        }
                    }
                })
            }
            (JsValueKind::BigInt, _) | (_, JsValueKind::BigInt) => {
                return Err(JSError::TypeError(
                    "Cannot mix BigInt and other types".into(),
                ));
            }
            _ => {
                let (a, b) = (to_int32(a.to_number()), to_int32(b.to_number()));

                JSValue::from_number(match op {
                    BitwiseOp::And => a & b,
                    BitwiseOp::Or => a | b,
                    BitwiseOp::Xor => a ^ b,
                    BitwiseOp::LeftShift => a << (b & 0x1f),
                    BitwiseOp::RightShift => a >> (b & 0x1f),
                } as f64)
            }
        };
        self.stack.push(result);
        Ok(())
    }

    fn get_iterator(&mut self, value: JSValue) -> JSResult<JSValue> {
        if JsValueKind::String == value.kind() {
            // 文字ごとに JSValue をボックス化する代わりに、入力文字列を共有する
            // StrSlice の配列を作る（文字列本体のコピーも char ごとのボックス化も発生しない）
            let (base, base_offset) = value.as_shared_string().unwrap();
            let string = &base[base_offset..];
            let ranges: Vec<_> = string
                .char_indices()
                .map(|(index, c)| base_offset + index..base_offset + index + c.len_utf8())
                .collect();
            let source =
                self.array_from_values(JSValue::str_slices_from_shared(base, ranges).collect());
            return Ok(indexed_iterator(source));
        }
        let object = if value.kind() == JsValueKind::Object {
            value.as_object().unwrap()
        } else {
            return Err(JSError::TypeError(format!(
                "{} is not iterable",
                value.type_of()
            )));
        };
        let iterator_method = object.borrow().get("@@iterator");
        if !matches!(
            iterator_method.kind(),
            JsValueKind::Undefined | JsValueKind::Null
        ) {
            let iterator = self.call(iterator_method, value.clone(), Vec::new())?;
            if !matches!(iterator.kind(), JsValueKind::Object) {
                return Err(JSError::TypeError(
                    "iterator method did not return an object".into(),
                ));
            }
            return Ok(iterator);
        }
        let length = object.borrow().get("length").to_number();
        if length.is_finite() && length >= 0.0 {
            return Ok(indexed_iterator(value));
        }
        Err(JSError::TypeError("value is not iterable".into()))
    }

    fn get_async_iterator(&mut self, value: JSValue) -> JSResult<JSValue> {
        if let Some(object) = value.as_object() {
            let iterator_method = object.borrow().get("@@asyncIterator");
            if !matches!(
                iterator_method.kind(),
                JsValueKind::Undefined | JsValueKind::Null
            ) {
                let iterator = self.call(iterator_method, value, Vec::new())?;
                if !matches!(iterator.kind(), JsValueKind::Object) {
                    return Err(JSError::TypeError(
                        "async iterator method did not return an object".into(),
                    ));
                }
                return Ok(iterator);
            }
        }

        // for-await also accepts synchronous iterables. Their values are
        // awaited by AsyncIteratorNext after each synchronous step.
        self.get_iterator(value)
    }

    fn collect_iterable_values(&mut self, value: JSValue) -> JSResult<Vec<JSValue>> {
        let iterator = self.get_iterator(value)?;
        let iterator_object = match iterator.kind() {
            JsValueKind::Object => iterator.as_object().unwrap(),
            _ => unreachable!("get_iterator must return an object"),
        };
        let mut values = Vec::new();
        loop {
            let fast_step = indexed_iterator_step(&iterator_object)?.or(
                crate::builtins::collection::iterator_step(self, &iterator_object)?,
            );
            if let Some(value) = fast_step {
                let Some(value) = value else {
                    break;
                };
                values.push(value);
                continue;
            }

            let next = iterator_object.borrow().get("next");
            let result = self.call(next, iterator.clone(), Vec::new())?;
            let result = match result.kind() {
                JsValueKind::Object => result.as_object().unwrap(),
                _ => {
                    return Err(JSError::TypeError(
                        "iterator result is not an object".into(),
                    ));
                }
            };
            if result.borrow().get("done").to_boolean() {
                break;
            }
            values.push(result.borrow().get("value"));
        }
        Ok(values)
    }
}

const INDEXED_ITERATOR_SOURCE: &str = "__pixi_indexed_iterator_source";
const INDEXED_ITERATOR_INDEX: &str = "__pixi_indexed_iterator_index";

fn indexed_iterator(source: JSValue) -> JSValue {
    let mut iterator = JSObject::new();
    iterator.set(INDEXED_ITERATOR_SOURCE.to_string(), source);
    iterator.set(
        INDEXED_ITERATOR_INDEX.to_string(),
        JSValue::from_number(0.0),
    );
    iterator.set(
        "next".to_string(),
        JSValue::from_native_function(indexed_iterator_next),
    );
    JSValue::from_object(Rc::new(RefCell::new(iterator)))
}

fn generator_iterator(source: JSValue) -> JSValue {
    let indexed_source = source.clone();
    let Some(iterator) = indexed_iterator(indexed_source).as_object() else {
        unreachable!("indexed iterator must be an object");
    };
    {
        let mut iterator = iterator.borrow_mut();
        // Copy properties from source if it is an object
        if let JsValueKind::Object = source.kind() {
            let src_obj = source.as_object().unwrap();
            for key in src_obj.borrow().keys() {
                if key != "__pixi_array__" {
                    iterator.set(key.clone(), src_obj.borrow().get(&key));
                }
            }
            iterator.set("length".to_string(), src_obj.borrow().get("length"));
        }
        iterator.set(
            "@@iterator".to_string(),
            JSValue::from_native_function(generator_iterator_identity),
        );
        iterator.set(
            "throw".to_string(),
            JSValue::from_native_function(generator_iterator_throw),
        );
    }
    JSValue::from_object(iterator)
}

fn generator_iterator_identity(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Ok(args.first().cloned().unwrap_or(JSValue::undefined()))
}

fn generator_iterator_throw(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    Err(JSError::Thrown(
        args.get(1).cloned().unwrap_or(JSValue::undefined()),
    ))
}

fn indexed_iterator_next(_vm: &mut VM, args: Vec<JSValue>) -> JSResult<JSValue> {
    // Ensure the first argument is an iterator object
    let iterator_val = args
        .first()
        .ok_or_else(|| JSError::TypeError("iterator next: invalid receiver".into()))?;
    let iterator = match iterator_val.kind() {
        JsValueKind::Object => iterator_val.as_object().unwrap(),
        _ => return Err(JSError::TypeError("iterator next: invalid receiver".into())),
    };

    let value = indexed_iterator_step(&iterator)?
        .ok_or_else(|| JSError::TypeError("iterator next: invalid source".into()))?;
    let mut result = JSObject::new();
    result.set(
        "value".to_string(),
        value.clone().unwrap_or(JSValue::undefined()),
    );
    result.set("done".to_string(), JSValue::from_bool(value.is_none()));
    Ok(JSValue::from_object(Rc::new(RefCell::new(result))))
}

fn indexed_iterator_step(iterator: &Rc<RefCell<JSObject>>) -> JSResult<Option<Option<JSValue>>> {
    // Retrieve the source object from the iterator's stored source value
    let source = match iterator.borrow().get(INDEXED_ITERATOR_SOURCE).as_object() {
        Some(obj) => obj,
        None => return Ok(None),
    };
    let index = iterator.borrow().get(INDEXED_ITERATOR_INDEX).to_number() as usize;
    let length = source.borrow().get("length").to_number().max(0.0) as usize;
    if index >= length {
        return Ok(Some(None));
    }
    // Increment the iterator index
    iterator.borrow_mut().set(
        INDEXED_ITERATOR_INDEX.to_string(),
        JSValue::from_number((index + 1) as f64),
    );
    Ok(Some(Some(source.borrow().get_index(index))))
}

impl Default for VM {
    /// デフォルト実装
    fn default() -> Self {
        Self::new()
    }
}

/// プロパティキーを `&str` として取り出す。文字列値なら借用（アロケーションなし）、
/// それ以外（数値キー等）はスクラッチバッファへ書き出して借用を返す。
fn key_str<'a>(key: &'a JSValue, scratch: &'a mut String) -> &'a str {
    if let Some(string) = key.as_string() {
        string
    } else {
        *scratch = key.to_console_string();
        scratch
    }
}

fn update_array_length_after_index_write(object: &Rc<RefCell<JSObject>>, index: Option<usize>) {
    if !object.borrow().is_array() {
        return;
    }
    let Some(index) = index else {
        return;
    };
    let required_length = index as u64 + 1;
    let current_length = object.borrow().get("length").to_number();
    if !current_length.is_finite() || current_length < required_length as f64 {
        object.borrow_mut().set(
            "length".to_string(),
            JSValue::from_number(required_length as f64),
        );
    }
}

fn inherited_property_descriptor(
    object: &Rc<RefCell<JSObject>>,
    key: &str,
) -> Option<crate::value::jsobject::Property> {
    let mut current = object.borrow().get_prototype();
    while let Some(prototype) = current {
        let (property, next) = {
            let prototype = prototype.borrow();
            (
                prototype.get_property_descriptor(key),
                prototype.get_prototype(),
            )
        };
        if property.is_some() {
            return property;
        }
        current = next;
    }
    None
}

fn to_uint32(value: f64) -> u32 {
    if value.is_finite() && value.fract() == 0.0 && value >= 0.0 && value <= u32::MAX as f64 {
        return value as u32;
    }
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    value.trunc().rem_euclid(4_294_967_296.0) as u32
}

fn to_int32(value: f64) -> i32 {
    if value.is_finite()
        && value.fract() == 0.0
        && value >= i32::MIN as f64
        && value <= i32::MAX as f64
    {
        return value as i32;
    }
    to_uint32(value) as i32
}

/// Prints a window of optimized bytecode around `center` with interned names and
/// string constants resolved. Diagnostic only (`PIXI_ERR_DUMP=1`).
pub fn dump_code_window(chunk: &BytecodeChunk, code: &[Opcode], center: usize) {
    let start = center.saturating_sub(14);
    let end = (center + 4).min(code.len());
    eprintln!("[pixi-dump] pc={center} window {start}..{end}");
    let intern = chunk.intern.borrow();
    for index in start..end {
        let opcode = &code[index];
        let detail = match opcode {
            Opcode::LoadVar(name) | Opcode::StoreVar(name) | Opcode::LoadVarGetIndex(name) => {
                format!(" name={}", intern.name(*name))
            }
            Opcode::LoadConst(index) => format!(
                " const={}",
                chunk
                    .constants
                    .get(*index)
                    .map(|value| value.to_console_string())
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect::<String>()
            ),
            Opcode::Construct(_, name) => format!(" construct={name:?}"),
            _ => String::new(),
        };
        let marker = if index == center { ">>" } else { "  " };
        eprintln!("[pixi-dump] {marker} {index:5} {opcode:?}{detail}");
    }
}
