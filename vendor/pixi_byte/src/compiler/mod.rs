pub mod optimize;
use crate::error::{JSError, JSResult};
use crate::intern::{FunctionParam, InternTable, NameId};
use crate::parser::{
    BinaryOp, BindingPattern, ClassField, ClassMethod, ClassMethodKind, Expression, Literal,
    ObjectProperty, PatternKey, Program, Statement, UnaryOp, VarKind,
};
use crate::value::JSValue;
use crate::value::jsvalue::{ArrowFunctionData, FunctionData, JsValueKind};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BYTECODE_ID: AtomicU64 = AtomicU64::new(1);

/// バイトコード命令
#[derive(Debug, Clone, PartialEq)]
pub enum Opcode {
    // スタック操作
    LoadConst(usize),          // 定数をスタックにロード
    LoadVar(NameId),           // 変数をスタックにロード
    StoreVar(NameId),          // スタックトップを変数に格納
    DefineVar(NameId),         // スタックトップを現在のスコープへ新しく束縛
    DefineVarIfAbsent(NameId), // var hoisting without replacing parameters
    EnterScope,
    CloneScope(Vec<NameId>),
    ExitScope,
    Pop,  // スタックトップを削除
    Dup,  // スタックトップを複製
    Dup2, // スタックトップの2値を複製

    LoadThis,

    // 算術演算
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Power,

    // 単項演算
    Neg,    // 符号反転
    Not,    // 論理否定
    BitNot, // ビット否定
    Increment,
    Decrement,

    // 比較演算
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
    In,
    Instanceof,

    // 論理演算
    And,
    Or,

    // ビット演算
    BitAnd,
    BitOr,
    BitXor,
    LeftShift,
    RightShift,
    UnsignedRightShift,

    // 配列・オブジェクト操作
    NewArray(usize), // 空の配列を作成（サイズ指定）
    NewObject,       // 空のオブジェクトを作成
    NewRegExp(String, String),
    GetProperty,        // obj[key] - スタックから key, obj をポップ、結果をプッシュ
    GetIndex,           // obj[index] - specialized array index access
    SetProperty,        // obj[key] = value - スタックから value, key, obj をポップ
    SetIndex,           // obj[index] = value - specialized array index assignment
    SetPropertyKeepOld, // postfix update用: obj, key, old, newからoldを残す
    SetIndexKeepOld,    // postfix update用 for array index
    DeleteProperty,     // delete obj[key] - スタックから key, obj をポップ
    ArrayPush,          // arr.push(value) - スタックから index, value をポップ、arr は残る
    ArrayAppend,
    ArrayAppendHole, // 配列の長さを1増やすが、要素は設定しない（スパース配列の空スロット用）
    ArrayExtend,
    ObjectSetProperty, // obj[key] = value - スタックから key, value をポップ、obj は残る
    ObjectSpread,      // source の列挙可能なown propertyをobjectへコピー
    /// Builds the object rest element of a binding pattern: `excluded` lists
    /// statically known keys, while the `dynamic` computed keys were pushed
    /// below the source in evaluation order.
    ObjectRest {
        excluded: Vec<NameId>,
        dynamic: usize,
    },
    ObjectDefineGetter, // object literal getter; object remains on the stack
    ObjectDefineSetter, // object literal setter; object remains on the stack
    Enumerate,          // for-in用の列挙可能なプロパティ名配列を生成
    GetIterator,
    GetAsyncIterator,
    IteratorNext(usize),
    AsyncIteratorNext(usize),
    MakeGeneratorIterator,

    // 関数操作
    CreateFunction(usize), // 定数プール内の関数オブジェクトを生成してプッシュ（func chunk idx）
    CallFunction(usize),   // 呼び出し（引数個数） - スタックから argN..arg1, func を使う
    CallFunctionNamed(usize, String),
    CallFunctionArray, // 呼び出し（展開済み引数配列） - スタック: ..., func, args
    CallMethod(usize), // メソッド呼び出し（arg count） - スタック: ..., object, property, arg1..argN
    CallMethodArray,
    CallFunctionOptional(usize),
    CallMethodOptional(usize),
    CallFunctionOptionalArray,
    CallMethodOptionalArray,
    Construct(usize, Option<String>), // コンストラクタ呼び出し（引数個数、診断用の名前）
    ConstructArray(Option<String>), // コンストラクタ呼び出し（展開済み引数配列） - スタック: ..., func, args

    /// 動的インポート: `import(specifier)` - スタック: ..., specifier
    DynamicImport(usize),

    // 制御フロー
    Jump(usize),        // 無条件ジャンプ
    JumpIfFalse(usize), // false の場合ジャンプ
    JumpIfTrue(usize),  // true の場合ジャンプ
    JumpIfNotNullish(usize),
    PushTry {
        catch_target: Option<usize>,
        finally_target: Option<usize>,
    },
    PopTry,
    BeginFinally,
    EndFinally,
    Throw,
    Return, // 関数から戻る

    // その他
    Typeof,
    Void,

    /// 最適化専用: `LoadVar` の直後に `GetIndex` が続く列を 1 命令に融合したもの。
    /// コンパイラはこの命令を生成せず、`vm::optimize` だけが作る。
    LoadVarGetIndex(NameId),
}

impl Opcode {
    fn remap_constants(mut self, offset: usize) -> Self {
        match self {
            Self::LoadConst(ref mut u) | Self::CreateFunction(ref mut u) => {
                *u = u.checked_add(offset).expect("constant index overflow")
            }
            Self::Jump(ref mut u)
            | Self::JumpIfFalse(ref mut u)
            | Self::JumpIfTrue(ref mut u)
            | Self::JumpIfNotNullish(ref mut u)
            | Self::IteratorNext(ref mut u)
            | Self::AsyncIteratorNext(ref mut u) => {
                *u = u.checked_add(offset).expect("jump target overflow")
            }
            Self::PushTry {
                ref mut catch_target,
                ref mut finally_target,
            } => {
                if let Some(target) = catch_target {
                    *target = target.checked_add(offset).expect("jump target overflow");
                }
                if let Some(target) = finally_target {
                    *target = target.checked_add(offset).expect("jump target overflow");
                }
            }
            _ => {}
        }
        self
    }

    pub(crate) fn remap_targets<F>(mut self, mut f: F) -> Self
    where
        F: FnMut(usize) -> usize,
    {
        match self {
            Self::Jump(ref mut u)
            | Self::JumpIfFalse(ref mut u)
            | Self::JumpIfTrue(ref mut u)
            | Self::JumpIfNotNullish(ref mut u)
            | Self::IteratorNext(ref mut u)
            | Self::AsyncIteratorNext(ref mut u) => {
                *u = f(*u);
            }
            Self::PushTry {
                ref mut catch_target,
                ref mut finally_target,
            } => {
                if let Some(target) = catch_target {
                    *target = f(*target);
                }
                if let Some(target) = finally_target {
                    *target = f(*target);
                }
            }
            _ => {}
        }
        self
    }
}

/// バイトコードチャンク
#[derive(Debug)]
pub struct BytecodeChunk {
    /// Stable identity retained when a function value is cloned.
    pub identity: u64,
    /// バイトコード命令列
    pub code: Vec<Opcode>,
    /// 定数プール
    pub constants: Vec<JSValue>,
    /// `add_constant` の重複検出を高速化するための、定数ハッシュの集合。
    pub constants_seen: std::collections::HashSet<u64>,
    /// 関数本体が `arguments` を参照するかどうか。
    ///
    /// `false` なら呼び出し時に未使用の `arguments` 配列を生成しない。
    /// 安全側のためにデフォルトは `true`（不明な場合は `arguments` を生成する）。
    pub uses_arguments: bool,
    /// `code` を最適化した命令列のキャッシュ。
    ///
    /// チャンクは実行中不変なので、初回の `execute` で 1 度だけ構築する。
    /// `emit` / `merge` で `code` が変わったら [`Self::invalidate_optimized`] で捨てる。
    optimized: std::cell::OnceCell<Vec<Opcode>>,
    /// このチャンクが参照する変数名を解決するための共有インターニングテーブル。
    ///
    /// コンパイル単位（トップレベル + 全ネスト関数）の**全チャンクが同一の
    /// `Rc` を共有する**。実行時に `LoadVar` のグローバルフォールバックなどで
    /// `NameId` を `&str` に戻すために使う。`NameId` は table-local なので、
    /// このテーブルは必ずその `NameId` を採番したものでなければならない。
    pub intern: Rc<RefCell<InternTable>>,
}

impl BytecodeChunk {
    /// 新しいバイトコードチャンクを作成（独立した新しいインターニングテーブルを持つ）。
    ///
    /// 通常は直接使わず、[`Compiler`] 経由で作成し、テーブルを共有すること。単体の
    /// チャンク（ネストを持たない・実行されない）を作るテスト用途を想定する。
    pub fn new() -> Self {
        Self::with_intern(Rc::new(RefCell::new(InternTable::new())))
    }

    /// 指定した共有インターニングテーブルを持つチャンクを作成。
    ///
    /// 同じ `Rc<RefCell<InternTable>>` を渡したチャンクどうしは、同一の
    /// コンパイル単位に属し、`NameId` を共有する。
    pub fn with_intern(intern: Rc<RefCell<InternTable>>) -> Self {
        Self {
            identity: NEXT_BYTECODE_ID.fetch_add(1, Ordering::Relaxed),
            code: Vec::new(),
            constants: Vec::new(),
            constants_seen: std::collections::HashSet::new(),
            uses_arguments: true,
            optimized: std::cell::OnceCell::new(),
            intern,
        }
    }

    /// `code` を最適化済みの命令列として返す（初回のみ最適化する）。
    pub(crate) fn optimized_code(&self) -> &[Opcode] {
        self.optimized.get_or_init(|| {
            let mut code = self.code.clone();
            crate::vm::optimize::optimize(&mut code);
            code
        })
    }

    /// 最適化済み命令列のキャッシュを捨てる。
    fn invalidate_optimized(&mut self) {
        self.optimized.take();
    }

    /// Merges BytecodeChunk.
    ///
    /// # Panics
    /// Panics if merging the chunks would cause a constant index to overflow.
    pub fn merge(&mut self, other: BytecodeChunk) {
        let constant_offset = self.constants.len();

        for constant in &other.constants {
            self.constants_seen.insert(jsvalue_hash(constant));
        }
        self.constants.extend(other.constants);

        for opcode in other.code {
            self.code.push(opcode.remap_constants(constant_offset));
        }
        self.invalidate_optimized();
    }

    /// 定数プールに値を追加し、そのインデックスを返す
    pub fn add_constant(&mut self, value: JSValue) -> usize {
        // 既存の定数を探す（ハッシュ集合で高速に除外判定する）
        if !self.constants_seen.insert(jsvalue_hash(&value)) {
            for (i, constant) in self.constants.iter().enumerate() {
                if constant.strict_equals(&value) {
                    return i;
                }
            }
        }

        // 新しい定数を追加
        let index = self.constants.len();
        self.constants.push(value);
        index
    }

    /// バイトコード命令を追加
    pub fn emit(&mut self, opcode: Opcode) {
        self.code.push(opcode);
        self.invalidate_optimized();
    }
}

/// クローンは同じ `code` を持つ新しいチャンクを作る。最適化キャッシュは
/// 空から作り直す（`identity` は引き継ぐ）。
impl Clone for BytecodeChunk {
    fn clone(&self) -> Self {
        Self {
            identity: self.identity,
            code: self.code.clone(),
            constants: self.constants.clone(),
            constants_seen: self.constants_seen.clone(),
            uses_arguments: self.uses_arguments,
            optimized: std::cell::OnceCell::new(),
            intern: Rc::clone(&self.intern),
        }
    }
}

impl Default for BytecodeChunk {
    /// デフォルト実装
    fn default() -> Self {
        Self::new()
    }
}

/// コンパイラ
pub struct Compiler {
    /// 生成されたバイトコードチャンク
    chunk: BytecodeChunk,
    /// 変数名の共有インターニングテーブル。
    ///
    /// **トップレベルからネスト関数まで、同一コンパイル単位内の全 `Compiler` が
    /// この `Rc<RefCell<InternTable>>` を共有する**（ネストは [`with_intern`] で
    /// 親のクローンを受け取る）。`NameId` は table-local なので、ネスト関数の
    /// 自由変数が外側環境の束縛キーと一致するには、この単一テーブル共有が必須。
    ///
    /// [`with_intern`]: Self::with_intern
    intern: Rc<RefCell<InternTable>>,
    loops: Vec<LoopContext>,
    break_scopes: Vec<Vec<usize>>,
    labels: Vec<LabelContext>,
    pending_loop_label: Option<String>,
    lexical_loop_depth: usize,
    next_temporary: usize,
    super_binding: Option<String>,
    generator_output: Option<String>,
}

struct LoopContext {
    continue_jumps: Vec<usize>,
}

struct LabelContext {
    name: String,
    is_iteration: bool,
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
    cleanup_depth: usize,
}

impl Compiler {
    /// 新しいコンパイラインスタンスを作成。
    ///
    /// **トップレベル専用**: 新しい独立した `InternTable` を生成する。
    /// ネスト関数のコンパイルには必ず [`with_intern`](Self::with_intern) を使い、
    /// 独自テーブルを生成しないこと。
    pub fn new() -> Self {
        let intern = Rc::new(RefCell::new(InternTable::new()));
        Self {
            chunk: BytecodeChunk::with_intern(Rc::clone(&intern)),
            intern,
            loops: Vec::new(),
            break_scopes: Vec::new(),
            labels: Vec::new(),
            pending_loop_label: None,
            lexical_loop_depth: 0,
            next_temporary: 0,
            super_binding: None,
            generator_output: None,
        }
    }

    /// Creates a top-level compiler that shares an engine-provided interning table.
    pub fn with_shared_intern(intern: Rc<RefCell<InternTable>>) -> Self {
        Self {
            chunk: BytecodeChunk::with_intern(Rc::clone(&intern)),
            intern,
            loops: Vec::new(),
            break_scopes: Vec::new(),
            labels: Vec::new(),
            pending_loop_label: None,
            lexical_loop_depth: 0,
            next_temporary: 0,
            super_binding: None,
            generator_output: None,
        }
    }

    /// 指定した共有インターニングテーブルを持つコンパイラを作成。
    ///
    /// **ネスト関数のコンパイルは必ずこのメソッドで**、親の `self.intern` を
    /// クローンして渡すこと。これによりネストコンパイラが独自テーブルを
    /// 生成することは構造的に防がれ、同一コンパイル単位の全チャンクが
    /// 同一の `NameId` 空間を共有する。
    pub(crate) fn with_intern(
        intern: Rc<RefCell<InternTable>>,
        super_binding: Option<String>,
    ) -> Self {
        Self {
            chunk: BytecodeChunk::with_intern(Rc::clone(&intern)),
            intern,
            loops: Vec::new(),
            break_scopes: Vec::new(),
            labels: Vec::new(),
            pending_loop_label: None,
            lexical_loop_depth: 0,
            next_temporary: 0,
            super_binding,
            generator_output: None,
        }
    }

    /// 変数名をインターニングして `NameId` を返す。
    ///
    /// `InternTable::intern` は既存名の lookup ではアロケートしない。
    fn intern_name(&mut self, name: &str) -> JSResult<NameId> {
        self.intern.borrow_mut().intern(name)
    }

    /// ASTをバイトコードにコンパイル
    pub fn compile(mut self, program: Program) -> JSResult<BytecodeChunk> {
        self.emit_var_declarations(&program.body)?;
        let mut executable = Vec::new();
        for statement in program.body {
            if matches!(&statement, Statement::FunctionDeclaration { .. }) {
                self.compile_statement(statement, false)?;
            } else {
                executable.push(statement);
            }
        }

        let len = executable.len();
        for (i, statement) in executable.into_iter().enumerate() {
            let is_last = i == len - 1;
            self.compile_statement(statement, is_last)?;
        }

        Ok(self.chunk)
    }

    fn compile_function(mut self, program: Program) -> JSResult<BytecodeChunk> {
        self.chunk.uses_arguments = statements_reference_arguments(&program.body);
        if let Some(output) = self.generator_output.clone() {
            self.chunk.emit(Opcode::NewArray(0));

            let name = self.intern_name(&output)?;
            self.chunk.emit(Opcode::DefineVar(name));
        }
        self.emit_var_declarations(&program.body)?;
        let mut executable = Vec::new();
        for statement in program.body {
            if matches!(&statement, Statement::FunctionDeclaration { .. }) {
                self.compile_statement(statement, false)?;
            } else {
                executable.push(statement);
            }
        }
        for statement in executable {
            self.compile_statement(statement, false)?;
        }
        if let Some(output) = self.generator_output.clone() {
            let name = self.intern_name(&output)?;
            self.chunk.emit(Opcode::LoadVar(name));
            self.chunk.emit(Opcode::MakeGeneratorIterator);
        } else {
            let undefined = self.chunk.add_constant(JSValue::undefined());
            self.chunk.emit(Opcode::LoadConst(undefined));
        }
        self.chunk.emit(Opcode::Return);
        Ok(self.chunk)
    }

    fn emit_var_declarations(&mut self, statements: &[Statement]) -> JSResult<()> {
        let mut names = Vec::new();
        collect_var_declarations(statements, &mut names);
        let mut emitted = HashSet::new();
        for name in names {
            if emitted.insert(name.clone()) {
                let undefined = self.chunk.add_constant(JSValue::undefined());
                self.chunk.emit(Opcode::LoadConst(undefined));
                let name = self.intern_name(&name)?;
                self.chunk.emit(Opcode::DefineVarIfAbsent(name));
            }
        }
        Ok(())
    }

    /// ステートメントをコンパイル
    fn compile_statement(&mut self, statement: Statement, is_last: bool) -> JSResult<()> {
        match statement {
            Statement::Empty => {
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::Block(body) => {
                self.compile_statements(body, is_last)?;
            }
            Statement::Labeled { label, body } => {
                let is_iteration = matches!(
                    &*body,
                    Statement::While { .. }
                        | Statement::DoWhile { .. }
                        | Statement::For { .. }
                        | Statement::ForIn { .. }
                        | Statement::ForOf { .. }
                );
                self.labels.push(LabelContext {
                    name: label.clone(),
                    is_iteration,
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    cleanup_depth: self.lexical_loop_depth,
                });
                if is_iteration {
                    self.pending_loop_label = Some(label);
                }
                self.compile_statement(*body, is_last)?;
                let context = self.labels.pop().expect("label context must exist");
                if !context.continue_jumps.is_empty() {
                    return Err(JSError::InternalError(
                        "labeled continue target is not an iteration statement".to_string(),
                    ));
                }
                let end = self.chunk.code.len();
                for jump in context.break_jumps {
                    self.patch_jump(jump, end);
                }
            }
            Statement::Expression(expr) => {
                self.compile_expression(expr)?;
                // 最後の式文の結果はスタックに残す（REPLスタイル）
                if !is_last {
                    self.chunk.emit(Opcode::Pop);
                }
            }
            Statement::VariableDeclaration { kind, declarations } => {
                for (name, init) in declarations {
                    if let Some(expr) = init {
                        self.compile_expression(expr)?;
                    } else {
                        let idx = self.chunk.add_constant(JSValue::undefined());
                        self.chunk.emit(Opcode::LoadConst(idx));
                    }

                    let name = self.intern_name(&name)?;
                    self.chunk.emit(if kind == VarKind::Var {
                        Opcode::StoreVar(name)
                    } else {
                        Opcode::DefineVar(name)
                    });
                }

                // 変数宣言の文は常にundefinedを返す
                if is_last {
                    let idx = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(idx));
                }
            }
            Statement::PatternDeclaration {
                kind,
                binding,
                init,
            } => {
                self.compile_expression(init)?;
                self.store_binding_pattern(&binding, kind != VarKind::Var)?;
                if is_last {
                    let idx = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(idx));
                }
            }
            Statement::Return(expr) => {
                if let Some(output) = self.generator_output.clone() {
                    if let Some(expr) = expr {
                        self.compile_expression(expr)?;
                        self.chunk.emit(Opcode::Pop);
                    }
                    let name = self.intern_name(&output)?;
                    self.chunk.emit(Opcode::LoadVar(name));
                    self.chunk.emit(Opcode::Return);
                    return Ok(());
                }
                if let Some(expr) = expr {
                    self.compile_expression(expr)?;
                } else {
                    let idx = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(idx));
                }
                self.chunk.emit(Opcode::Return);
            }
            Statement::FunctionDeclaration {
                name,
                params,
                body,
                is_generator,
            } => {
                self.emit_function_value(Some(name.clone()), params, body, None, is_generator)?;
                let name = self.intern_name(&name)?;
                self.chunk.emit(Opcode::DefineVar(name));
            }
            Statement::If {
                test,
                consequent,
                alternate,
            } => {
                self.compile_expression(test)?;
                let branch = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));
                self.compile_statements(consequent, is_last && alternate.is_none())?;

                if let Some(alternate) = alternate {
                    let end_jump = self.chunk.code.len();
                    self.chunk.emit(Opcode::Jump(usize::MAX));
                    let alternate_start = self.chunk.code.len();
                    self.patch_jump(branch, alternate_start);
                    self.compile_statements(alternate, is_last)?;
                    let end = self.chunk.code.len();
                    self.patch_jump(end_jump, end);
                } else {
                    let end = self.chunk.code.len();
                    self.patch_jump(branch, end);
                }
            }
            Statement::While { test, body } => {
                let loop_label = self.pending_loop_label.take();
                let loop_start = self.chunk.code.len();
                self.compile_expression(test)?;
                let exit_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));
                self.loops.push(LoopContext {
                    continue_jumps: Vec::new(),
                });
                self.break_scopes.push(Vec::new());
                self.compile_statements(body, false)?;
                let continue_jumps = {
                    let loop_context = self.loops.last_mut().expect("loop context must exist");
                    std::mem::take(&mut loop_context.continue_jumps)
                };
                for continue_jump in continue_jumps {
                    self.patch_jump(continue_jump, loop_start);
                }
                self.patch_labeled_continues(loop_label.as_deref(), loop_start)?;
                self.chunk.emit(Opcode::Jump(loop_start));

                let exit_target = self.chunk.code.len();
                self.patch_jump(exit_jump, exit_target);
                self.loops.pop().expect("loop context must exist");
                for break_jump in self.break_scopes.pop().expect("break scope must exist") {
                    self.patch_jump(break_jump, exit_target);
                }
                self.patch_labeled_breaks(loop_label.as_deref(), exit_target)?;
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::DoWhile { body, test } => {
                let loop_label = self.pending_loop_label.take();
                let loop_start = self.chunk.code.len();
                self.loops.push(LoopContext {
                    continue_jumps: Vec::new(),
                });
                self.break_scopes.push(Vec::new());
                self.compile_statements(body, false)?;

                let condition_start = self.chunk.code.len();
                let continue_jumps = {
                    let loop_context = self.loops.last_mut().expect("loop context must exist");
                    std::mem::take(&mut loop_context.continue_jumps)
                };
                for continue_jump in continue_jumps {
                    self.patch_jump(continue_jump, condition_start);
                }
                self.patch_labeled_continues(loop_label.as_deref(), condition_start)?;
                self.compile_expression(test)?;
                let exit_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));
                self.chunk.emit(Opcode::Jump(loop_start));

                let exit_target = self.chunk.code.len();
                self.patch_jump(exit_jump, exit_target);
                self.loops.pop().expect("loop context must exist");
                for break_jump in self.break_scopes.pop().expect("break scope must exist") {
                    self.patch_jump(break_jump, exit_target);
                }
                self.patch_labeled_breaks(loop_label.as_deref(), exit_target)?;
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::For {
                init,
                test,
                update,
                body,
            } => {
                let loop_label = self.pending_loop_label.take();
                let lexical_bindings = init
                    .as_deref()
                    .map(loop_lexical_binding_names)
                    .unwrap_or_default();
                self.mark_labeled_loop_scope(loop_label.as_deref(), !lexical_bindings.is_empty())?;
                if !lexical_bindings.is_empty() {
                    self.chunk.emit(Opcode::EnterScope);
                    self.lexical_loop_depth += 1;
                }
                if let Some(init) = init {
                    self.compile_statement(*init, false)?;
                }
                let loop_start = self.chunk.code.len();
                if let Some(test) = test {
                    self.compile_expression(test)?;
                } else {
                    let truthy = self.chunk.add_constant(JSValue::from_bool(true));
                    self.chunk.emit(Opcode::LoadConst(truthy));
                }
                let exit_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));
                self.loops.push(LoopContext {
                    continue_jumps: Vec::new(),
                });
                self.break_scopes.push(Vec::new());
                self.compile_statements(body, false)?;
                if !lexical_bindings.is_empty() {
                    self.lexical_loop_depth -= 1;
                }

                let update_start = self.chunk.code.len();
                let continue_jumps = {
                    let loop_context = self.loops.last_mut().expect("loop context must exist");
                    std::mem::take(&mut loop_context.continue_jumps)
                };
                for continue_jump in continue_jumps {
                    self.patch_jump(continue_jump, update_start);
                }
                self.patch_labeled_continues(loop_label.as_deref(), update_start)?;
                if !lexical_bindings.is_empty() {
                    let mut ids = Vec::with_capacity(lexical_bindings.len());
                    for lexical_binding in &lexical_bindings {
                        ids.push(self.intern_name(lexical_binding)?);
                    }
                    self.chunk.emit(Opcode::CloneScope(ids));
                }
                for update in update {
                    self.compile_expression(update)?;
                    self.chunk.emit(Opcode::Pop);
                }
                self.chunk.emit(Opcode::Jump(loop_start));

                let exit_cleanup = self.chunk.code.len();
                if !lexical_bindings.is_empty() {
                    self.chunk.emit(Opcode::ExitScope);
                }
                self.patch_jump(exit_jump, exit_cleanup);
                self.loops.pop().expect("loop context must exist");
                for break_jump in self.break_scopes.pop().expect("break scope must exist") {
                    self.patch_jump(break_jump, exit_cleanup);
                }
                self.patch_labeled_breaks(loop_label.as_deref(), exit_cleanup)?;
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::ForIn {
                binding,
                kind,
                right,
                body,
            } => {
                let loop_label = self.pending_loop_label.take();
                let keys = format!("__pixi_for_in_keys_{}", self.next_temporary);
                let index = format!("__pixi_for_in_index_{}", self.next_temporary);
                self.next_temporary += 1;

                self.compile_expression(right)?;
                self.chunk.emit(Opcode::Enumerate);
                let name = self.intern_name(&keys)?;
                self.chunk.emit(Opcode::DefineVar(name));
                let zero = self.chunk.add_constant(JSValue::from_number(0.0));
                self.chunk.emit(Opcode::LoadConst(zero));
                let name = self.intern_name(&index)?;
                self.chunk.emit(Opcode::DefineVar(name));
                let lexical_binding = matches!(kind, Some(VarKind::Let | VarKind::Const));
                self.mark_labeled_loop_scope(loop_label.as_deref(), lexical_binding)?;

                let loop_start = self.chunk.code.len();
                let name = self.intern_name(&index)?;
                self.chunk.emit(Opcode::LoadVar(name));
                let name = self.intern_name(&keys)?;
                self.chunk.emit(Opcode::LoadVar(name));
                let length = self
                    .chunk
                    .add_constant(JSValue::from_string("length".to_string()));
                self.chunk.emit(Opcode::LoadConst(length));
                self.chunk.emit(Opcode::GetProperty);
                self.chunk.emit(Opcode::Lt);
                let exit_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));

                let name = self.intern_name(&keys)?;
                self.chunk.emit(Opcode::LoadVar(name));
                let name = self.intern_name(&index)?;
                self.chunk.emit(Opcode::LoadVar(name));
                self.chunk.emit(Opcode::GetProperty);
                if lexical_binding {
                    self.chunk.emit(Opcode::EnterScope);
                }
                self.store_binding_pattern(&binding, lexical_binding)?;

                self.loops.push(LoopContext {
                    continue_jumps: Vec::new(),
                });
                self.break_scopes.push(Vec::new());
                if lexical_binding {
                    self.lexical_loop_depth += 1;
                }
                self.compile_statements(body, false)?;
                if lexical_binding {
                    self.lexical_loop_depth -= 1;
                }

                let update_start = self.chunk.code.len();
                let continue_jumps = {
                    let loop_context = self.loops.last_mut().expect("loop context must exist");
                    std::mem::take(&mut loop_context.continue_jumps)
                };
                for continue_jump in continue_jumps {
                    self.patch_jump(continue_jump, update_start);
                }
                self.patch_labeled_continues(loop_label.as_deref(), update_start)?;
                if lexical_binding {
                    self.chunk.emit(Opcode::ExitScope);
                }
                let name = self.intern_name(&index)?;
                self.chunk.emit(Opcode::LoadVar(name));
                let one = self.chunk.add_constant(JSValue::from_number(1.0));
                self.chunk.emit(Opcode::LoadConst(one));
                self.chunk.emit(Opcode::Add);
                let name = self.intern_name(&index)?;
                self.chunk.emit(Opcode::StoreVar(name));
                self.chunk.emit(Opcode::Jump(loop_start));

                let break_cleanup = self.chunk.code.len();
                if lexical_binding {
                    self.chunk.emit(Opcode::ExitScope);
                }
                let exit_target = self.chunk.code.len();
                self.patch_jump(exit_jump, exit_target);
                self.loops.pop().expect("loop context must exist");
                for break_jump in self.break_scopes.pop().expect("break scope must exist") {
                    self.patch_jump(break_jump, break_cleanup);
                }
                self.patch_labeled_breaks(loop_label.as_deref(), break_cleanup)?;
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::ForOf {
                binding,
                kind,
                right,
                body,
                is_await,
            } => {
                let loop_label = self.pending_loop_label.take();
                let iterator = format!("__pixi_for_of_iterator_{}", self.next_temporary);
                self.next_temporary += 1;

                self.compile_expression(right)?;
                self.chunk.emit(if is_await {
                    Opcode::GetAsyncIterator
                } else {
                    Opcode::GetIterator
                });
                let name = self.intern_name(&iterator)?;
                self.chunk.emit(Opcode::DefineVar(name));
                let lexical_binding = matches!(kind, Some(VarKind::Let | VarKind::Const));
                self.mark_labeled_loop_scope(loop_label.as_deref(), lexical_binding)?;

                let loop_start = self.chunk.code.len();
                let name = self.intern_name(&iterator)?;
                self.chunk.emit(Opcode::LoadVar(name));
                let exit_jump = self.chunk.code.len();
                self.chunk.emit(if is_await {
                    Opcode::AsyncIteratorNext(usize::MAX)
                } else {
                    Opcode::IteratorNext(usize::MAX)
                });
                if lexical_binding {
                    self.chunk.emit(Opcode::EnterScope);
                }
                self.store_binding_pattern(&binding, lexical_binding)?;

                self.loops.push(LoopContext {
                    continue_jumps: Vec::new(),
                });
                self.break_scopes.push(Vec::new());
                if lexical_binding {
                    self.lexical_loop_depth += 1;
                }
                self.compile_statements(body, false)?;
                if lexical_binding {
                    self.lexical_loop_depth -= 1;
                }

                let update_start = self.chunk.code.len();
                let continue_jumps = {
                    let loop_context = self.loops.last_mut().expect("loop context must exist");
                    std::mem::take(&mut loop_context.continue_jumps)
                };
                for continue_jump in continue_jumps {
                    self.patch_jump(continue_jump, update_start);
                }
                self.patch_labeled_continues(loop_label.as_deref(), update_start)?;
                if lexical_binding {
                    self.chunk.emit(Opcode::ExitScope);
                }
                self.chunk.emit(Opcode::Jump(loop_start));

                let break_cleanup = self.chunk.code.len();
                if lexical_binding {
                    self.chunk.emit(Opcode::ExitScope);
                }
                let exit_target = self.chunk.code.len();
                self.patch_jump(exit_jump, exit_target);
                self.loops.pop().expect("loop context must exist");
                for break_jump in self.break_scopes.pop().expect("break scope must exist") {
                    self.patch_jump(break_jump, break_cleanup);
                }
                self.patch_labeled_breaks(loop_label.as_deref(), break_cleanup)?;
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::With { object, body } => {
                let _ = (object, body);
                return Err(JSError::InternalError(
                    "unsupported with statement".to_string(),
                ));
            }
            Statement::Debugger => {
                return Err(JSError::InternalError(
                    "unsupported debugger statement".to_string(),
                ));
            }
            Statement::Throw(expression) => {
                self.compile_expression(expression)?;
                self.chunk.emit(Opcode::Throw);
            }
            Statement::Try {
                block,
                handler,
                finalizer,
            } => {
                let try_start = self.chunk.code.len();
                self.chunk.emit(Opcode::PushTry {
                    catch_target: None,
                    finally_target: None,
                });
                self.compile_statements(block, false)?;
                self.chunk.emit(Opcode::PopTry);
                let try_exit = self.chunk.code.len();
                self.chunk.emit(Opcode::Jump(usize::MAX));

                let catch_start = handler.as_ref().map(|_| self.chunk.code.len());
                let mut catch_try = None;
                let mut catch_exit = None;
                if let Some((binding, body)) = handler {
                    if finalizer.is_some() {
                        catch_try = Some(self.chunk.code.len());
                        self.chunk.emit(Opcode::PushTry {
                            catch_target: None,
                            finally_target: None,
                        });
                    }
                    // A catch parameter is lexical to the catch block. Keep it
                    // in a child environment so it cannot overwrite a function
                    // parameter or local with the same name.
                    self.chunk.emit(Opcode::EnterScope);
                    if let Some(binding) = binding {
                        let name = self.intern_name(&binding)?;
                        self.chunk.emit(Opcode::DefineVar(name));
                    } else {
                        self.chunk.emit(Opcode::Pop);
                    }
                    self.compile_statements(body, false)?;
                    self.chunk.emit(Opcode::ExitScope);
                    if finalizer.is_some() {
                        self.chunk.emit(Opcode::PopTry);
                    }
                    catch_exit = Some(self.chunk.code.len());
                    self.chunk.emit(Opcode::Jump(usize::MAX));
                }

                if let Some(finalizer) = finalizer {
                    let normal_finally = self.chunk.code.len();
                    self.chunk.emit(Opcode::BeginFinally);
                    let finally_start = self.chunk.code.len();
                    self.compile_statements(finalizer, false)?;
                    self.chunk.emit(Opcode::EndFinally);

                    self.patch_jump(try_exit, normal_finally);
                    if let Some(catch_exit) = catch_exit {
                        self.patch_jump(catch_exit, normal_finally);
                    }
                    self.patch_try(try_start, catch_start, Some(finally_start));
                    if let Some(catch_try) = catch_try {
                        self.patch_try(catch_try, None, Some(finally_start));
                    }
                    if is_last {
                        let undefined = self.chunk.add_constant(JSValue::undefined());
                        self.chunk.emit(Opcode::LoadConst(undefined));
                    }
                } else {
                    let end = self.chunk.code.len();
                    self.patch_jump(try_exit, end);
                    if let Some(catch_exit) = catch_exit {
                        self.patch_jump(catch_exit, end);
                    }
                    self.patch_try(try_start, catch_start, None);
                    if is_last {
                        let undefined = self.chunk.add_constant(JSValue::undefined());
                        self.chunk.emit(Opcode::LoadConst(undefined));
                    }
                }
            }
            Statement::Switch {
                discriminant,
                cases,
            } => {
                let temporary = format!("__pixi_switch_{}", self.next_temporary);
                self.next_temporary += 1;
                self.compile_expression(discriminant)?;
                let name = self.intern_name(&temporary)?;
                self.chunk.emit(Opcode::DefineVar(name));

                let mut case_jumps = Vec::new();
                for (case_index, (test, _)) in cases.iter().enumerate() {
                    let Some(test) = test else {
                        continue;
                    };
                    let name = self.intern_name(&temporary)?;
                    self.chunk.emit(Opcode::LoadVar(name));
                    self.compile_expression(test.clone())?;
                    self.chunk.emit(Opcode::StrictEq);
                    let jump = self.chunk.code.len();
                    self.chunk.emit(Opcode::JumpIfTrue(usize::MAX));
                    case_jumps.push((jump, case_index));
                }
                let default_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::Jump(usize::MAX));

                self.break_scopes.push(Vec::new());
                let mut case_starts = Vec::with_capacity(cases.len());
                let mut default_index = None;
                for (case_index, (test, body)) in cases.into_iter().enumerate() {
                    case_starts.push(self.chunk.code.len());
                    if test.is_none() {
                        default_index = Some(case_index);
                    }
                    self.compile_statements(body, false)?;
                }
                let end = self.chunk.code.len();
                for (jump, case_index) in case_jumps {
                    self.patch_jump(jump, case_starts[case_index]);
                }
                self.patch_jump(
                    default_jump,
                    default_index.map(|index| case_starts[index]).unwrap_or(end),
                );
                for break_jump in self.break_scopes.pop().expect("break scope must exist") {
                    self.patch_jump(break_jump, end);
                }
                if is_last {
                    let undefined = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(undefined));
                }
            }
            Statement::Break(label) => {
                if let Some(label) = label {
                    let Some(cleanup_depth) = self
                        .labels
                        .iter()
                        .rev()
                        .find(|context| context.name == label)
                        .map(|context| context.cleanup_depth)
                    else {
                        return Err(JSError::InternalError(format!(
                            "unknown break label '{label}'"
                        )));
                    };
                    self.emit_scope_cleanup(cleanup_depth);
                    let jump = self.chunk.code.len();
                    self.chunk.emit(Opcode::Jump(usize::MAX));
                    let context = self
                        .labels
                        .iter_mut()
                        .rev()
                        .find(|context| context.name == label)
                        .expect("validated break label must exist");
                    context.break_jumps.push(jump);
                } else {
                    let jump = self.chunk.code.len();
                    self.chunk.emit(Opcode::Jump(usize::MAX));
                    let Some(break_scope) = self.break_scopes.last_mut() else {
                        return Err(JSError::InternalError(
                            "break used outside of a loop or switch".to_string(),
                        ));
                    };
                    break_scope.push(jump);
                }
            }
            Statement::Continue(label) => {
                if let Some(label) = label {
                    let Some((is_iteration, cleanup_depth)) = self
                        .labels
                        .iter()
                        .rev()
                        .find(|context| context.name == label)
                        .map(|context| (context.is_iteration, context.cleanup_depth))
                    else {
                        return Err(JSError::InternalError(format!(
                            "unknown continue label '{label}'"
                        )));
                    };
                    if !is_iteration {
                        return Err(JSError::InternalError(format!(
                            "continue label '{label}' is not an iteration statement"
                        )));
                    }
                    self.emit_scope_cleanup(cleanup_depth);
                    let jump = self.chunk.code.len();
                    self.chunk.emit(Opcode::Jump(usize::MAX));
                    let context = self
                        .labels
                        .iter_mut()
                        .rev()
                        .find(|context| context.name == label)
                        .expect("validated continue label must exist");
                    context.continue_jumps.push(jump);
                } else {
                    let jump = self.chunk.code.len();
                    self.chunk.emit(Opcode::Jump(usize::MAX));
                    let Some(loop_context) = self.loops.last_mut() else {
                        return Err(JSError::InternalError(
                            "continue used outside of a loop".to_string(),
                        ));
                    };
                    loop_context.continue_jumps.push(jump);
                }
            }
            Statement::ImportDeclaration { .. }
            | Statement::ExportNamedDeclaration { .. }
            | Statement::ExportDefaultDeclaration { .. }
            | Statement::ExportAllDeclaration { .. } => {
                // TODO: compile ES modules properly (bindings/graph). Temporary no-op.
                if is_last {
                    let idx = self.chunk.add_constant(JSValue::undefined());
                    self.chunk.emit(Opcode::LoadConst(idx));
                }
            }
        }
        Ok(())
    }

    fn compile_statements(&mut self, statements: Vec<Statement>, keep_last: bool) -> JSResult<()> {
        let len = statements.len();
        for (index, statement) in statements.into_iter().enumerate() {
            self.compile_statement(statement, keep_last && index + 1 == len)?;
        }
        Ok(())
    }

    fn patch_jump(&mut self, index: usize, target: usize) {
        match &mut self.chunk.code[index] {
            Opcode::Jump(destination)
            | Opcode::JumpIfFalse(destination)
            | Opcode::JumpIfTrue(destination)
            | Opcode::JumpIfNotNullish(destination)
            | Opcode::IteratorNext(destination)
            | Opcode::AsyncIteratorNext(destination) => *destination = target,
            _ => unreachable!("attempted to patch a non-jump opcode"),
        }
    }

    fn patch_labeled_continues(&mut self, label: Option<&str>, target: usize) -> JSResult<()> {
        let Some(label) = label else {
            return Ok(());
        };
        let jumps = {
            let Some(context) = self
                .labels
                .iter_mut()
                .rev()
                .find(|context| context.name == label)
            else {
                return Err(JSError::InternalError(format!(
                    "unknown continue label '{label}'"
                )));
            };
            std::mem::take(&mut context.continue_jumps)
        };
        for jump in jumps {
            self.patch_jump(jump, target);
        }
        Ok(())
    }

    fn patch_labeled_breaks(&mut self, label: Option<&str>, target: usize) -> JSResult<()> {
        let Some(label) = label else {
            return Ok(());
        };
        let jumps = {
            let Some(context) = self
                .labels
                .iter_mut()
                .rev()
                .find(|context| context.name == label)
            else {
                return Err(JSError::InternalError(format!(
                    "unknown break label '{label}'"
                )));
            };
            std::mem::take(&mut context.break_jumps)
        };
        for jump in jumps {
            self.patch_jump(jump, target);
        }
        Ok(())
    }

    fn mark_labeled_loop_scope(&mut self, label: Option<&str>, lexical: bool) -> JSResult<()> {
        let Some(label) = label else {
            return Ok(());
        };
        let Some(context) = self
            .labels
            .iter_mut()
            .rev()
            .find(|context| context.name == label)
        else {
            return Err(JSError::InternalError(format!(
                "unknown loop label '{label}'"
            )));
        };
        if lexical {
            context.cleanup_depth = self.lexical_loop_depth + 1;
        }
        Ok(())
    }

    fn emit_scope_cleanup(&mut self, target_depth: usize) {
        for _ in target_depth..self.lexical_loop_depth {
            self.chunk.emit(Opcode::ExitScope);
        }
    }

    fn patch_try(
        &mut self,
        index: usize,
        catch_target: Option<usize>,
        finally_target: Option<usize>,
    ) {
        let Opcode::PushTry {
            catch_target: catch,
            finally_target: finally,
        } = &mut self.chunk.code[index]
        else {
            unreachable!("attempted to patch a non-try opcode");
        };
        *catch = catch_target;
        *finally = finally_target;
    }

    /// 式をコンパイル
    fn compile_expression(&mut self, expression: Expression) -> JSResult<()> {
        match expression {
            Expression::Literal(lit) => {
                let value = match lit {
                    Literal::Undefined => JSValue::undefined(),
                    Literal::Null => JSValue::null(),
                    Literal::Boolean(b) => JSValue::from_bool(b),
                    Literal::Number(n) => JSValue::from_number(n),
                    Literal::BigInt(n) => JSValue::from_bigint(n.parse().map_err(|_| {
                        JSError::InternalError(format!("Invalid BigInt literal: {n}"))
                    })?),
                    Literal::String(s) => JSValue::from_string(s),
                };
                let idx = self.chunk.add_constant(value);
                self.chunk.emit(Opcode::LoadConst(idx));
            }
            Expression::Identifier(name) => {
                let name = self.intern_name(&name)?;
                self.chunk.emit(Opcode::LoadVar(name));
            }
            Expression::Binary { op, left, right } => {
                if matches!(op, BinaryOp::And | BinaryOp::Or | BinaryOp::Nullish) {
                    self.compile_expression(*left)?;
                    self.chunk.emit(Opcode::Dup);
                    let branch = self.chunk.code.len();
                    self.chunk.emit(match op {
                        BinaryOp::And => Opcode::JumpIfFalse(usize::MAX),
                        BinaryOp::Or => Opcode::JumpIfTrue(usize::MAX),
                        BinaryOp::Nullish => Opcode::JumpIfNotNullish(usize::MAX),
                        _ => unreachable!(),
                    });
                    self.chunk.emit(Opcode::Pop);
                    self.compile_expression(*right)?;
                    let end = self.chunk.code.len();
                    self.patch_jump(branch, end);
                    return Ok(());
                }

                self.compile_expression(*left)?;
                self.compile_expression(*right)?;

                let opcode = match op {
                    BinaryOp::Add => Opcode::Add,
                    BinaryOp::Sub => Opcode::Sub,
                    BinaryOp::Mul => Opcode::Mul,
                    BinaryOp::Div => Opcode::Div,
                    BinaryOp::Mod => Opcode::Mod,
                    BinaryOp::Power => Opcode::Power,
                    BinaryOp::Eq => Opcode::Eq,
                    BinaryOp::NotEq => Opcode::NotEq,
                    BinaryOp::StrictEq => Opcode::StrictEq,
                    BinaryOp::StrictNotEq => Opcode::StrictNotEq,
                    BinaryOp::Lt => Opcode::Lt,
                    BinaryOp::Gt => Opcode::Gt,
                    BinaryOp::LtEq => Opcode::LtEq,
                    BinaryOp::GtEq => Opcode::GtEq,
                    BinaryOp::In => Opcode::In,
                    BinaryOp::Instanceof => Opcode::Instanceof,
                    BinaryOp::And | BinaryOp::Or | BinaryOp::Nullish => unreachable!(),
                    BinaryOp::BitAnd => Opcode::BitAnd,
                    BinaryOp::BitOr => Opcode::BitOr,
                    BinaryOp::BitXor => Opcode::BitXor,
                    BinaryOp::LeftShift => Opcode::LeftShift,
                    BinaryOp::RightShift => Opcode::RightShift,
                    BinaryOp::UnsignedRightShift => Opcode::UnsignedRightShift,
                };
                self.chunk.emit(opcode);
            }
            Expression::Unary { op, arg } => {
                if op == UnaryOp::Delete {
                    match *arg {
                        Expression::MemberAccess {
                            object, property, ..
                        } => {
                            self.compile_expression(*object)?;
                            self.compile_expression(*property)?;
                            self.chunk.emit(Opcode::DeleteProperty);
                        }
                        Expression::Identifier(_) => {
                            let value = self.chunk.add_constant(JSValue::from_bool(false));
                            self.chunk.emit(Opcode::LoadConst(value));
                        }
                        expression => {
                            self.compile_expression(expression)?;
                            self.chunk.emit(Opcode::Pop);
                            let value = self.chunk.add_constant(JSValue::from_bool(true));
                            self.chunk.emit(Opcode::LoadConst(value));
                        }
                    }
                    return Ok(());
                }
                self.compile_expression(*arg)?;

                let opcode = match op {
                    UnaryOp::Plus => return Ok(()), // +x は x と同じ
                    UnaryOp::Minus => Opcode::Neg,
                    UnaryOp::Not => Opcode::Not,
                    UnaryOp::BitNot => Opcode::BitNot,
                    UnaryOp::Typeof => Opcode::Typeof,
                    UnaryOp::Void => Opcode::Void,
                    UnaryOp::Delete => unreachable!(),
                };
                self.chunk.emit(opcode);
            }
            Expression::Assignment { left, right } => {
                match *left {
                    Expression::Identifier(name) => {
                        self.compile_expression(*right)?;
                        let name = self.intern_name(&name)?;
                        self.chunk.emit(Opcode::StoreVar(name));
                        self.chunk.emit(Opcode::LoadVar(name));
                    }
                    Expression::MemberAccess {
                        object,
                        property,
                        computed,
                    } => {
                        // obj[prop] = value の形式
                        // スタック順序: [obj, key, value]
                        self.compile_expression(*object)?;
                        if computed {
                            self.compile_expression(*property)?;
                        } else {
                            // obj.prop の場合、property は文字列リテラル
                            self.compile_expression(*property)?;
                        }
                        self.compile_expression(*right)?;
                        if computed {
                            self.chunk.emit(Opcode::SetIndex);
                        } else {
                            self.chunk.emit(Opcode::SetProperty);
                        }
                    }
                    target @ (Expression::ArrayLiteral(_) | Expression::ObjectLiteral(_)) => {
                        let pattern = assignment_binding_pattern(target)?;
                        self.compile_expression(*right)?;
                        self.chunk.emit(Opcode::Dup);
                        self.store_binding_pattern(&pattern, false)?;
                    }
                    target => {
                        return Err(JSError::TypeError(format!(
                            "Invalid assignment target: {target:?}"
                        )));
                    }
                }
            }
            Expression::Update {
                arg,
                increment,
                prefix,
            } => match *arg {
                Expression::Identifier(name) => {
                    let name = self.intern_name(&name)?;
                    self.chunk.emit(Opcode::LoadVar(name));
                    if !prefix {
                        self.chunk.emit(Opcode::Dup);
                    }
                    self.chunk.emit(if increment {
                        Opcode::Increment
                    } else {
                        Opcode::Decrement
                    });
                    if prefix {
                        self.chunk.emit(Opcode::Dup);
                    }
                    self.chunk.emit(Opcode::StoreVar(name));
                }
                Expression::MemberAccess {
                    object,
                    property,
                    computed,
                } => {
                    self.compile_expression(*object)?;
                    self.compile_expression(*property)?;
                    self.chunk.emit(Opcode::Dup2);
                    if computed {
                        self.chunk.emit(Opcode::GetIndex);
                    } else {
                        self.chunk.emit(Opcode::GetProperty);
                    }
                    if !prefix {
                        self.chunk.emit(Opcode::Dup);
                    }
                    self.chunk.emit(if increment {
                        Opcode::Increment
                    } else {
                        Opcode::Decrement
                    });
                    if prefix {
                        if computed {
                            self.chunk.emit(Opcode::SetIndex);
                        } else {
                            self.chunk.emit(Opcode::SetProperty);
                        }
                    } else {
                        if computed {
                            self.chunk.emit(Opcode::SetIndexKeepOld);
                        } else {
                            self.chunk.emit(Opcode::SetPropertyKeepOld);
                        }
                    }
                }
                _ => {
                    return Err(JSError::TypeError("Invalid update target".to_string()));
                }
            },
            Expression::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.compile_expression(*test)?;
                let alternate_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));
                self.compile_expression(*consequent)?;
                let end_jump = self.chunk.code.len();
                self.chunk.emit(Opcode::Jump(usize::MAX));
                let alternate_start = self.chunk.code.len();
                self.patch_jump(alternate_jump, alternate_start);
                self.compile_expression(*alternate)?;
                let end = self.chunk.code.len();
                self.patch_jump(end_jump, end);
            }
            Expression::Sequence(expressions) => {
                let len = expressions.len();
                for (index, expression) in expressions.into_iter().enumerate() {
                    self.compile_expression(expression)?;
                    if index + 1 < len {
                        self.chunk.emit(Opcode::Pop);
                    }
                }
            }
            Expression::This => {
                self.chunk.emit(Opcode::LoadThis);
            }
            Expression::Super => {
                let binding = self.super_binding.clone().ok_or_else(|| {
                    JSError::InternalError("'super' is only valid inside a derived class".into())
                })?;
                let name = self.intern_name(&binding)?;
                self.chunk.emit(Opcode::LoadVar(name));
            }
            Expression::ArrayLiteral(elements) => {
                // 空の配列を作成してスタックにプッシュ
                self.chunk.emit(Opcode::NewArray(0));

                // 各要素をコンパイルして配列に追加
                for element in elements {
                    match element {
                        Expression::Spread(value) => {
                            self.compile_expression(*value)?;
                            self.chunk.emit(Opcode::ArrayExtend);
                        }
                        Expression::Hole => {
                            // スパース配列の空スロット：長さだけ増やし、要素は設定しない
                            self.chunk.emit(Opcode::ArrayAppendHole);
                        }
                        value => {
                            self.compile_expression(value)?;
                            self.chunk.emit(Opcode::ArrayAppend);
                        }
                    }
                }
            }
            Expression::TemplateObject { cooked, raw } => {
                self.chunk.emit(Opcode::NewArray(0));
                for value in cooked {
                    let value = self.chunk.add_constant(JSValue::from_string(value));
                    self.chunk.emit(Opcode::LoadConst(value));
                    self.chunk.emit(Opcode::ArrayAppend);
                }
                self.chunk.emit(Opcode::NewArray(0));
                for value in raw {
                    let value = self.chunk.add_constant(JSValue::from_string(value));
                    self.chunk.emit(Opcode::LoadConst(value));
                    self.chunk.emit(Opcode::ArrayAppend);
                }
                let key = self
                    .chunk
                    .add_constant(JSValue::from_string("raw".to_string()));
                self.chunk.emit(Opcode::LoadConst(key));
                self.chunk.emit(Opcode::ObjectSetProperty);
            }
            Expression::ObjectLiteral(properties) => {
                // 空のオブジェクトを作成してスタックにプッシュ
                self.chunk.emit(Opcode::NewObject);

                // 各プロパティを設定
                for property in properties {
                    if let ObjectProperty::Spread(source) = property {
                        self.compile_expression(source)?;
                        self.chunk.emit(Opcode::ObjectSpread);
                        continue;
                    }
                    if let ObjectProperty::ComputedData { key, value } = property {
                        self.compile_expression(value)?;
                        self.compile_expression(key)?;
                        self.chunk.emit(Opcode::ObjectSetProperty);
                        continue;
                    }
                    let (key, value, opcode) = match property {
                        ObjectProperty::Data { key, value } => {
                            (key, value, Opcode::ObjectSetProperty)
                        }
                        ObjectProperty::Getter { key, body } => (
                            key,
                            Expression::Function {
                                name: None,
                                params: Vec::new(),
                                body,
                                is_generator: false,
                            },
                            Opcode::ObjectDefineGetter,
                        ),
                        ObjectProperty::Setter {
                            key,
                            parameter,
                            body,
                        } => (
                            key,
                            Expression::Function {
                                name: None,
                                params: vec![parameter],
                                body,
                                is_generator: false,
                            },
                            Opcode::ObjectDefineSetter,
                        ),
                        ObjectProperty::ComputedData { .. } | ObjectProperty::Spread(_) => {
                            unreachable!()
                        }
                    };
                    self.compile_expression(value)?;
                    let key_idx = self.chunk.add_constant(JSValue::from_string(key));
                    self.chunk.emit(Opcode::LoadConst(key_idx));
                    self.chunk.emit(opcode);
                }
            }
            Expression::RegExpLiteral { pattern, flags } => {
                self.chunk.emit(Opcode::NewRegExp(pattern, flags));
            }
            Expression::MemberAccess {
                object,
                property,
                computed,
            } => {
                // obj[prop] または obj.prop
                self.compile_expression(*object)?;
                if computed {
                    // obj[prop] - property を評価
                    self.compile_expression(*property)?;
                    self.chunk.emit(Opcode::GetIndex);
                } else {
                    // obj.prop - property は文字列リテラル
                    self.compile_expression(*property)?;
                    self.chunk.emit(Opcode::GetProperty);
                }
            }
            Expression::OptionalMemberAccess {
                object,
                property,
                computed,
            } => {
                self.compile_expression(*object)?;
                self.compile_expression(*property)?;
                if computed {
                    self.chunk.emit(Opcode::GetIndex);
                } else {
                    self.chunk.emit(Opcode::GetProperty);
                }
            }
            Expression::MetaProperty { meta, property } => {
                match meta {
                    crate::parser::MetaPropertyKind::NewTarget if property == "target" => {
                        let name = self.intern_name("__pixi_new_target")?;
                        self.chunk.emit(Opcode::LoadVar(name));
                    }
                    // `import.meta` reads a host-maintained global object so the
                    // URL can follow the script being evaluated: bundled module
                    // code uses `new URL(asset, import.meta.url)`.
                    crate::parser::MetaPropertyKind::ImportMeta if property == "meta" => {
                        let name = self.intern_name(crate::vm::VM::IMPORT_META_GLOBAL)?;
                        self.chunk.emit(Opcode::LoadVar(name));
                    }
                    _ => {
                        return Err(JSError::InternalError(format!(
                            "unsupported meta property: {meta:?}.{property}"
                        )));
                    }
                }
            }
            Expression::Function {
                name,
                params,
                body,
                is_generator,
            } => {
                self.emit_function_value(name, params, body, None, is_generator)?;
            }
            Expression::ArrowFunction { params, body } => {
                let mut param_ids = Vec::with_capacity(params.len());
                for param in &params {
                    if let Some(rest) = param.strip_prefix("...") {
                        param_ids.push(FunctionParam::Rest(self.intern_name(rest)?));
                    } else {
                        param_ids.push(FunctionParam::Positional(self.intern_name(param)?));
                    }
                }
                let program = Program { body };
                let function_chunk = Compiler::with_intern(Rc::clone(&self.intern), None)
                    .compile_function(program)?;
                let func_value = JSValue::from_arrow_function(ArrowFunctionData {
                    chunk: Rc::new(function_chunk),
                    params: Rc::new(param_ids),
                    env: None,
                    lexical_this: None,
                    lexical_new_target: None,
                    identity: 0,
                });
                let idx = self.chunk.add_constant(func_value);
                self.chunk.emit(Opcode::CreateFunction(idx));
            }
            Expression::Call { callee, args } => {
                if matches!(&*callee, Expression::Super) {
                    let binding = self.super_binding.clone().ok_or_else(|| {
                        JSError::InternalError(
                            "'super' is only valid inside a derived class".into(),
                        )
                    })?;
                    let name = self.intern_name(&binding)?;
                    self.chunk.emit(Opcode::LoadVar(name));
                    let call = self
                        .chunk
                        .add_constant(JSValue::from_string("call".to_string()));
                    self.chunk.emit(Opcode::LoadConst(call));
                    if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                        self.chunk.emit(Opcode::NewArray(0));
                        self.chunk.emit(Opcode::LoadThis);
                        self.chunk.emit(Opcode::ArrayAppend);
                        for arg in args {
                            match arg {
                                Expression::Spread(value) => {
                                    self.compile_expression(*value)?;
                                    self.chunk.emit(Opcode::ArrayExtend);
                                }
                                value => {
                                    self.compile_expression(value)?;
                                    self.chunk.emit(Opcode::ArrayAppend);
                                }
                            }
                        }
                        self.chunk.emit(Opcode::CallMethodArray);
                    } else {
                        self.chunk.emit(Opcode::LoadThis);
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        self.chunk.emit(Opcode::CallMethod(args.len() + 1));
                    }
                    return Ok(());
                }
                if let Expression::MemberAccess {
                    object, property, ..
                } = &*callee
                    && matches!(&**object, Expression::Super)
                    && !matches!(&**property, Expression::Literal(Literal::String(name)) if name == "apply")
                {
                    let binding = self.super_binding.clone().ok_or_else(|| {
                        JSError::InternalError(
                            "'super' is only valid inside a derived class".into(),
                        )
                    })?;
                    let name = self.intern_name(&binding)?;
                    self.chunk.emit(Opcode::LoadVar(name));
                    let prototype = self
                        .chunk
                        .add_constant(JSValue::from_string("prototype".to_string()));
                    self.chunk.emit(Opcode::LoadConst(prototype));
                    self.chunk.emit(Opcode::GetProperty);
                    self.compile_expression(*property.clone())?;
                    self.chunk.emit(Opcode::GetProperty);
                    if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                        let apply = self
                            .chunk
                            .add_constant(JSValue::from_string("apply".to_string()));
                        self.chunk.emit(Opcode::LoadConst(apply));
                        self.chunk.emit(Opcode::LoadThis);
                        self.chunk.emit(Opcode::NewArray(0));
                        for arg in args {
                            match arg {
                                Expression::Spread(value) => {
                                    self.compile_expression(*value)?;
                                    self.chunk.emit(Opcode::ArrayExtend);
                                }
                                value => {
                                    self.compile_expression(value)?;
                                    self.chunk.emit(Opcode::ArrayAppend);
                                }
                            }
                        }
                        self.chunk.emit(Opcode::CallMethod(2));
                    } else {
                        let call = self
                            .chunk
                            .add_constant(JSValue::from_string("call".to_string()));
                        self.chunk.emit(Opcode::LoadConst(call));
                        self.chunk.emit(Opcode::LoadThis);
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        self.chunk.emit(Opcode::CallMethod(args.len() + 1));
                    }
                    return Ok(());
                }
                // MemberAccess (obj.prop(args)) は receiver を使うので専用の CallMethod を出す
                if let Expression::MemberAccess {
                    object,
                    property,
                    computed: _,
                } = *callee
                {
                    self.compile_expression(*object)?;
                    self.compile_expression(*property)?;

                    if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                        self.chunk.emit(Opcode::NewArray(0));
                        for arg in args {
                            match arg {
                                Expression::Spread(value) => {
                                    self.compile_expression(*value)?;
                                    self.chunk.emit(Opcode::ArrayExtend);
                                }
                                value => {
                                    self.compile_expression(value)?;
                                    self.chunk.emit(Opcode::ArrayAppend);
                                }
                            }
                        }
                        self.chunk.emit(Opcode::CallMethodArray);
                    } else {
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        self.chunk.emit(Opcode::CallMethod(args.len()));
                    }
                } else {
                    // 動的インポート: import(specifier)
                    if matches!(&*callee, Expression::Identifier(name) if name == "import") {
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        self.chunk.emit(Opcode::DynamicImport(args.len()));
                        return Ok(());
                    }
                    // 通常の関数呼び出し
                    let callee_name = match &*callee {
                        Expression::Identifier(name) => Some(name.clone()),
                        _ => None,
                    };
                    self.compile_expression(*callee)?;
                    if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                        self.chunk.emit(Opcode::NewArray(0));
                        for arg in args {
                            match arg {
                                Expression::Spread(value) => {
                                    self.compile_expression(*value)?;
                                    self.chunk.emit(Opcode::ArrayExtend);
                                }
                                value => {
                                    self.compile_expression(value)?;
                                    self.chunk.emit(Opcode::ArrayAppend);
                                }
                            }
                        }
                        self.chunk.emit(Opcode::CallFunctionArray);
                    } else {
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        let arg_count = args.len();
                        self.chunk.emit(if let Some(name) = callee_name {
                            Opcode::CallFunctionNamed(arg_count, name)
                        } else {
                            Opcode::CallFunction(arg_count)
                        });
                    }
                }
            }
            Expression::OptionalCall { callee, args } => match *callee {
                Expression::OptionalMemberAccess {
                    object, property, ..
                }
                | Expression::MemberAccess {
                    object, property, ..
                } => {
                    self.compile_expression(*object)?;
                    self.compile_expression(*property)?;
                    if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                        self.chunk.emit(Opcode::NewArray(0));
                        for arg in args {
                            match arg {
                                Expression::Spread(value) => {
                                    self.compile_expression(*value)?;
                                    self.chunk.emit(Opcode::ArrayExtend);
                                }
                                value => {
                                    self.compile_expression(value)?;
                                    self.chunk.emit(Opcode::ArrayAppend);
                                }
                            }
                        }
                        self.chunk.emit(Opcode::CallMethodOptionalArray);
                    } else {
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        self.chunk.emit(Opcode::CallMethodOptional(args.len()));
                    }
                }
                callee => {
                    self.compile_expression(callee)?;
                    if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                        self.chunk.emit(Opcode::NewArray(0));
                        for arg in args {
                            match arg {
                                Expression::Spread(value) => {
                                    self.compile_expression(*value)?;
                                    self.chunk.emit(Opcode::ArrayExtend);
                                }
                                value => {
                                    self.compile_expression(value)?;
                                    self.chunk.emit(Opcode::ArrayAppend);
                                }
                            }
                        }
                        self.chunk.emit(Opcode::CallFunctionOptionalArray);
                    } else {
                        for arg in &args {
                            self.compile_expression(arg.clone())?;
                        }
                        self.chunk.emit(Opcode::CallFunctionOptional(args.len()));
                    }
                }
            },
            Expression::New { callee, args } => {
                let constructor_name = match callee.as_ref() {
                    Expression::Identifier(name) => Some(name.clone()),
                    _ => None,
                };
                self.compile_expression(*callee)?;
                if args.iter().any(|arg| matches!(arg, Expression::Spread(_))) {
                    self.chunk.emit(Opcode::NewArray(0));
                    for arg in args {
                        match arg {
                            Expression::Spread(value) => {
                                self.compile_expression(*value)?;
                                self.chunk.emit(Opcode::ArrayExtend);
                            }
                            value => {
                                self.compile_expression(value)?;
                                self.chunk.emit(Opcode::ArrayAppend);
                            }
                        }
                    }
                    self.chunk.emit(Opcode::ConstructArray(constructor_name));
                } else {
                    for arg in &args {
                        self.compile_expression(arg.clone())?;
                    }
                    self.chunk
                        .emit(Opcode::Construct(args.len(), constructor_name));
                }
            }
            Expression::Class {
                name,
                super_class,
                constructor,
                methods,
                fields,
            } => {
                self.compile_class_expression(
                    name,
                    super_class.map(|value| *value),
                    constructor,
                    methods,
                    fields,
                )?;
            }
            Expression::Yield { value, delegate } => {
                let output = self
                    .generator_output
                    .clone()
                    .ok_or_else(|| JSError::InternalError("yield outside generator".to_string()))?;
                let name = self.intern_name(&output)?;
                self.chunk.emit(Opcode::LoadVar(name));
                self.compile_expression(*value)?;
                self.chunk.emit(if delegate {
                    Opcode::ArrayExtend
                } else {
                    Opcode::ArrayAppend
                });
                self.chunk.emit(Opcode::Pop);
                let undefined = self.chunk.add_constant(JSValue::undefined());
                self.chunk.emit(Opcode::LoadConst(undefined));
            }
            Expression::Spread(_) => {
                return Err(JSError::InternalError(
                    "spread expression is not valid in this position".to_string(),
                ));
            }
            Expression::Hole => {}
        }
        Ok(())
    }

    fn emit_function_value(
        &mut self,
        name: Option<String>,
        params: Vec<String>,
        body: Vec<Statement>,
        super_binding: Option<String>,
        is_generator: bool,
    ) -> JSResult<()> {
        let mut param_ids = Vec::with_capacity(params.len());
        for param in &params {
            if let Some(rest) = param.strip_prefix("...") {
                param_ids.push(FunctionParam::Rest(self.intern_name(rest)?));
            } else {
                param_ids.push(FunctionParam::Positional(self.intern_name(param)?));
            }
        }
        let name_id = match name {
            Some(ref n) => Some(self.intern_name(n)?),
            None => None,
        };
        let mut compiler = Compiler::with_intern(Rc::clone(&self.intern), super_binding);
        if is_generator {
            compiler.generator_output = Some("__pixi_generator_values".to_string());
        }
        let function_chunk = compiler.compile_function(Program { body })?;
        let value = JSValue::from_function(FunctionData {
            chunk: Rc::new(function_chunk),
            params: Rc::new(param_ids),
            env: None,
            name: name_id,
            identity: 0,
        });
        let index = self.chunk.add_constant(value);
        self.chunk.emit(Opcode::CreateFunction(index));
        Ok(())
    }

    fn store_binding_pattern(&mut self, pattern: &BindingPattern, define: bool) -> JSResult<()> {
        match pattern {
            BindingPattern::Identifier(name) => {
                let name = self.intern_name(name)?;
                self.chunk.emit(if define {
                    Opcode::DefineVar(name)
                } else {
                    Opcode::StoreVar(name)
                });
            }
            BindingPattern::Target(Expression::MemberAccess {
                object, property, ..
            }) => {
                let value = format!("__pixi_pattern_value_{}", self.next_temporary);
                self.next_temporary += 1;
                let name = self.intern_name(&value)?;
                self.chunk.emit(Opcode::DefineVar(name));
                self.compile_expression(*object.clone())?;
                self.compile_expression(*property.clone())?;
                self.chunk.emit(Opcode::LoadVar(name));
                self.chunk.emit(Opcode::SetProperty);
                self.chunk.emit(Opcode::Pop);
            }
            BindingPattern::Target(target) => {
                return Err(JSError::TypeError(format!(
                    "Invalid destructuring assignment target: {target:?}"
                )));
            }
            BindingPattern::Array(items) => {
                let source = format!("__pixi_pattern_{}", self.next_temporary);
                self.next_temporary += 1;
                let source_name = self.intern_name(&source)?;
                self.chunk.emit(Opcode::DefineVar(source_name));
                for (index, item) in items.iter().enumerate() {
                    let Some(item) = item else { continue };
                    match item {
                        BindingPattern::Rest(rest) => {
                            self.emit_array_slice(&source, index)?;
                            self.store_binding_pattern(rest, define)?;
                        }
                        item => {
                            self.chunk.emit(Opcode::LoadVar(source_name));
                            let index = self.chunk.add_constant(JSValue::from_number(index as f64));
                            self.chunk.emit(Opcode::LoadConst(index));
                            self.chunk.emit(Opcode::GetProperty);
                            self.store_binding_pattern(item, define)?;
                        }
                    }
                }
            }
            BindingPattern::Object(properties) => {
                let source = format!("__pixi_pattern_{}", self.next_temporary);
                self.next_temporary += 1;
                let source_name = self.intern_name(&source)?;
                self.chunk.emit(Opcode::DefineVar(source_name));
                let mut excluded = Vec::new();
                // Computed keys are evaluated once, in property order, and kept
                // in temporaries so a later rest element can exclude them too.
                let mut computed_keys: Vec<NameId> = Vec::new();
                for (key, item) in properties {
                    if let BindingPattern::Rest(rest) = item {
                        for &key_name in &computed_keys {
                            self.chunk.emit(Opcode::LoadVar(key_name));
                        }
                        self.chunk.emit(Opcode::LoadVar(source_name));
                        self.chunk.emit(Opcode::ObjectRest {
                            excluded: excluded.clone(),
                            dynamic: computed_keys.len(),
                        });
                        self.store_binding_pattern(rest, define)?;
                        continue;
                    }
                    match key {
                        PatternKey::Static(key) => {
                            excluded.push(self.intern_name(key)?);
                            self.chunk.emit(Opcode::LoadVar(source_name));
                            let key = self.chunk.add_constant(JSValue::from_string(key.clone()));
                            self.chunk.emit(Opcode::LoadConst(key));
                        }
                        PatternKey::Computed(key) => {
                            self.compile_expression(key.clone())?;
                            let name = format!("__pixi_pattern_key_{}", self.next_temporary);
                            self.next_temporary += 1;
                            let name = self.intern_name(&name)?;
                            self.chunk.emit(Opcode::DefineVar(name));
                            computed_keys.push(name);
                            self.chunk.emit(Opcode::LoadVar(source_name));
                            self.chunk.emit(Opcode::LoadVar(name));
                        }
                    }
                    self.chunk.emit(Opcode::GetProperty);
                    self.store_binding_pattern(item, define)?;
                }
            }
            BindingPattern::Rest(rest) => self.store_binding_pattern(rest, define)?,
            BindingPattern::Default(pattern, default) => {
                let source = format!("__pixi_pattern_default_{}", self.next_temporary);
                self.next_temporary += 1;
                let source_name = self.intern_name(&source)?;
                self.chunk.emit(Opcode::DefineVar(source_name));
                self.chunk.emit(Opcode::LoadVar(source_name));
                let undefined = self.chunk.add_constant(JSValue::undefined());
                self.chunk.emit(Opcode::LoadConst(undefined));
                self.chunk.emit(Opcode::StrictEq);
                let keep_value = self.chunk.code.len();
                self.chunk.emit(Opcode::JumpIfFalse(usize::MAX));
                self.compile_expression(default.clone())?;
                self.chunk.emit(Opcode::StoreVar(source_name));
                let target = self.chunk.code.len();
                self.patch_jump(keep_value, target);
                self.chunk.emit(Opcode::LoadVar(source_name));
                self.store_binding_pattern(pattern, define)?;
            }
        }
        Ok(())
    }

    fn emit_array_slice(&mut self, source: &str, start: usize) -> JSResult<()> {
        let name = self.intern_name("Array")?;
        self.chunk.emit(Opcode::LoadVar(name));
        let prototype = self
            .chunk
            .add_constant(JSValue::from_string("prototype".to_string()));
        self.chunk.emit(Opcode::LoadConst(prototype));
        self.chunk.emit(Opcode::GetProperty);
        let slice = self
            .chunk
            .add_constant(JSValue::from_string("slice".to_string()));
        self.chunk.emit(Opcode::LoadConst(slice));
        self.chunk.emit(Opcode::GetProperty);
        let call = self
            .chunk
            .add_constant(JSValue::from_string("call".to_string()));
        self.chunk.emit(Opcode::LoadConst(call));
        let name = self.intern_name(source)?;
        self.chunk.emit(Opcode::LoadVar(name));
        let start = self.chunk.add_constant(JSValue::from_number(start as f64));
        self.chunk.emit(Opcode::LoadConst(start));
        self.chunk.emit(Opcode::CallMethod(2));
        Ok(())
    }

    fn compile_class_expression(
        &mut self,
        name: Option<String>,
        super_class: Option<Expression>,
        constructor: Option<ClassMethod>,
        methods: Vec<ClassMethod>,
        fields: Vec<ClassField>,
    ) -> JSResult<()> {
        let id = self.next_temporary;
        self.next_temporary += 1;
        let class_binding = format!("__pixi_class_{id}");
        let super_binding = super_class.as_ref().map(|_| format!("__pixi_super_{id}"));

        if let (Some(expression), Some(binding)) = (super_class, super_binding.as_ref()) {
            self.compile_expression(expression)?;
            let name = self.intern_name(binding)?;
            self.chunk.emit(Opcode::DefineVar(name));
        }

        // A named class expression has an inner self-name binding that is
        // visible to its constructor, fields, and methods, but not outside the
        // expression. Create its lexical scope before emitting those closures.
        let class_name_binding = if let Some(name) = name.as_ref() {
            self.chunk.emit(Opcode::EnterScope);
            let binding = self.intern_name(name)?;
            let undefined = self.chunk.add_constant(JSValue::undefined());
            self.chunk.emit(Opcode::LoadConst(undefined));
            self.chunk.emit(Opcode::DefineVar(binding));
            Some(binding)
        } else {
            None
        };

        let (instance_fields, static_fields): (Vec<ClassField>, Vec<ClassField>) =
            fields.into_iter().partition(|field| !field.is_static);
        let field_inits = instance_fields
            .iter()
            .map(Self::class_field_initializer_statement)
            .collect::<Vec<_>>();

        let (params, body) = match constructor {
            Some(method) => {
                let mut body = method.body;
                if super_binding.is_some() && body.is_empty() {
                    // An explicit empty derived constructor has no super()
                    // and no object return. Fail when invoked, not when the
                    // class is defined. Instance fields never run here.
                    body.push(Statement::Throw(Expression::New {
                        callee: Box::new(Expression::Identifier("ReferenceError".into())),
                        args: vec![Expression::Literal(Literal::String(
                            "Derived constructor must call super()".into(),
                        ))],
                    }));
                } else if super_binding.is_some() {
                    // Derived classes: instance fields run right after `super()`,
                    // which is (in practice) the first statement of the body.
                    body.splice(1..1, field_inits);
                } else {
                    body.splice(0..0, field_inits);
                }
                (method.params, body)
            }
            None if super_binding.is_some() => {
                let mut body = vec![Statement::Expression(Expression::Call {
                    callee: Box::new(Expression::MemberAccess {
                        object: Box::new(Expression::Super),
                        property: Box::new(Expression::Literal(Literal::String(
                            "apply".to_string(),
                        ))),
                        computed: false,
                    }),
                    args: vec![
                        Expression::This,
                        Expression::Identifier("arguments".to_string()),
                    ],
                })];
                body.splice(1..1, field_inits);
                (Vec::new(), body)
            }
            None => (Vec::new(), field_inits),
        };
        self.emit_function_value(name.clone(), params, body, super_binding.clone(), false)?;
        let class_binding_name = self.intern_name(&class_binding)?;
        self.chunk.emit(Opcode::DefineVar(class_binding_name));

        if let Some(binding) = class_name_binding {
            self.chunk.emit(Opcode::LoadVar(class_binding_name));
            self.chunk.emit(Opcode::StoreVar(binding));
        }

        if let Some(super_binding) = super_binding.as_ref() {
            self.emit_set_prototype(&class_binding, super_binding, false)?;
            self.emit_set_prototype(&class_binding, super_binding, true)?;
        }

        for method in methods {
            if method.is_static {
                self.chunk.emit(Opcode::LoadVar(class_binding_name));
            } else {
                self.chunk.emit(Opcode::LoadVar(class_binding_name));
                let prototype = self
                    .chunk
                    .add_constant(JSValue::from_string("prototype".to_string()));
                self.chunk.emit(Opcode::LoadConst(prototype));
                self.chunk.emit(Opcode::GetProperty);
            }
            let accessor_opcode = match method.kind {
                ClassMethodKind::Method => None,
                ClassMethodKind::Getter => Some(Opcode::ObjectDefineGetter),
                ClassMethodKind::Setter => Some(Opcode::ObjectDefineSetter),
            };
            if accessor_opcode.is_some() {
                self.emit_function_value(
                    Some(method.name.clone()),
                    method.params.clone(),
                    method.body.clone(),
                    super_binding.clone(),
                    method.is_generator,
                )?;
            }
            if let Some(computed_name) = method.computed_name {
                self.compile_expression(*computed_name)?;
            } else {
                let key = self
                    .chunk
                    .add_constant(JSValue::from_string(method.name.clone()));
                self.chunk.emit(Opcode::LoadConst(key));
            }
            if let Some(opcode) = accessor_opcode {
                self.chunk.emit(opcode);
            } else {
                self.emit_function_value(
                    Some(method.name.clone()),
                    method.params,
                    method.body,
                    super_binding.clone(),
                    method.is_generator,
                )?;
                self.chunk.emit(Opcode::SetProperty);
            }
            self.chunk.emit(Opcode::Pop);
        }

        for field in static_fields {
            self.chunk.emit(Opcode::LoadVar(class_binding_name));
            if let Some(computed_name) = field.computed_name {
                self.compile_expression(*computed_name)?;
            } else {
                let key = self
                    .chunk
                    .add_constant(JSValue::from_string(field.name.clone()));
                self.chunk.emit(Opcode::LoadConst(key));
            }
            match field.initializer {
                Some(initializer) => self.compile_expression(initializer)?,
                None => self.compile_expression(Expression::Literal(Literal::Undefined))?,
            }
            self.chunk.emit(Opcode::SetProperty);
            self.chunk.emit(Opcode::Pop);
        }

        self.chunk.emit(Opcode::LoadVar(class_binding_name));
        if name.is_some() {
            self.chunk.emit(Opcode::ExitScope);
        }
        Ok(())
    }

    fn class_field_initializer_statement(field: &ClassField) -> Statement {
        let property =
            field.computed_name.as_ref().cloned().unwrap_or_else(|| {
                Box::new(Expression::Literal(Literal::String(field.name.clone())))
            });
        Statement::Expression(Expression::Assignment {
            left: Box::new(Expression::MemberAccess {
                object: Box::new(Expression::This),
                property,
                computed: field.computed_name.is_some(),
            }),
            right: Box::new(
                field
                    .initializer
                    .clone()
                    .unwrap_or(Expression::Literal(Literal::Undefined)),
            ),
        })
    }

    fn emit_set_prototype(
        &mut self,
        class_binding: &str,
        super_binding: &str,
        prototype: bool,
    ) -> JSResult<()> {
        let name = self.intern_name("Object")?;
        let class_binding_name = self.intern_name(class_binding)?;
        let super_binding_name = self.intern_name(super_binding)?;
        self.chunk.emit(Opcode::LoadVar(name));
        let method = self
            .chunk
            .add_constant(JSValue::from_string("setPrototypeOf".to_string()));
        self.chunk.emit(Opcode::LoadConst(method));
        if prototype {
            self.chunk.emit(Opcode::LoadVar(class_binding_name));
            let property = self
                .chunk
                .add_constant(JSValue::from_string("prototype".to_string()));
            self.chunk.emit(Opcode::LoadConst(property));
            self.chunk.emit(Opcode::GetProperty);
            self.chunk.emit(Opcode::LoadVar(super_binding_name));
            let property = self
                .chunk
                .add_constant(JSValue::from_string("prototype".to_string()));
            self.chunk.emit(Opcode::LoadConst(property));
            self.chunk.emit(Opcode::GetProperty);
        } else {
            self.chunk.emit(Opcode::LoadVar(class_binding_name));
            self.chunk.emit(Opcode::LoadVar(super_binding_name));
        }
        self.chunk.emit(Opcode::CallMethod(2));
        self.chunk.emit(Opcode::Pop);
        Ok(())
    }
}

fn loop_lexical_binding_names(statement: &Statement) -> Vec<String> {
    match statement {
        Statement::VariableDeclaration {
            kind: VarKind::Let | VarKind::Const,
            declarations,
        } => declarations.iter().map(|(name, _)| name.clone()).collect(),
        Statement::PatternDeclaration {
            kind: VarKind::Let | VarKind::Const,
            binding,
            ..
        } => {
            let mut names = Vec::new();
            binding_pattern_names(binding, &mut names);
            names
        }
        _ => Vec::new(),
    }
}

fn collect_var_declarations(statements: &[Statement], names: &mut Vec<String>) {
    for statement in statements {
        match statement {
            Statement::VariableDeclaration { kind, declarations } if *kind == VarKind::Var => {
                names.extend(declarations.iter().map(|(name, _)| name.clone()));
            }
            Statement::PatternDeclaration {
                kind: VarKind::Var,
                binding,
                ..
            } => binding_pattern_names(binding, names),
            Statement::Block(body)
            | Statement::While { body, .. }
            | Statement::DoWhile { body, .. } => collect_var_declarations(body, names),
            Statement::With { body, .. } => {
                collect_var_declarations(std::slice::from_ref(body.as_ref()), names);
            }
            Statement::Labeled { body, .. } => {
                collect_var_declarations(std::slice::from_ref(body.as_ref()), names);
            }
            Statement::If {
                consequent,
                alternate,
                ..
            } => {
                collect_var_declarations(consequent, names);
                if let Some(alternate) = alternate {
                    collect_var_declarations(alternate, names);
                }
            }
            Statement::For { init, body, .. } => {
                if let Some(init) = init {
                    collect_var_declarations(std::slice::from_ref(init.as_ref()), names);
                }
                collect_var_declarations(body, names);
            }
            Statement::ForIn {
                binding,
                kind,
                body,
                ..
            } => {
                if *kind == Some(VarKind::Var) {
                    binding_pattern_names(binding, names);
                }
                collect_var_declarations(body, names);
            }
            Statement::ForOf {
                binding,
                kind,
                body,
                ..
            } => {
                if *kind == Some(VarKind::Var) {
                    binding_pattern_names(binding, names);
                }
                collect_var_declarations(body, names);
            }
            Statement::Try {
                block,
                handler,
                finalizer,
            } => {
                collect_var_declarations(block, names);
                if let Some((_, body)) = handler {
                    collect_var_declarations(body, names);
                }
                if let Some(finalizer) = finalizer {
                    collect_var_declarations(finalizer, names);
                }
            }
            Statement::Switch { cases, .. } => {
                for (_, body) in cases {
                    collect_var_declarations(body, names);
                }
            }
            Statement::ExportNamedDeclaration { declaration, .. } => {
                if let Some(declaration) = declaration {
                    collect_var_declarations(std::slice::from_ref(declaration.as_ref()), names);
                }
            }
            Statement::ExportDefaultDeclaration { declaration } => {
                collect_var_declarations(std::slice::from_ref(declaration.as_ref()), names);
            }
            Statement::Empty
            | Statement::Expression(_)
            | Statement::VariableDeclaration { .. }
            | Statement::PatternDeclaration { .. }
            | Statement::Return(_)
            | Statement::FunctionDeclaration { .. }
            | Statement::Throw(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Debugger
            | Statement::ImportDeclaration { .. }
            | Statement::ExportAllDeclaration { .. } => {}
        }
    }
}

fn binding_pattern_names(pattern: &BindingPattern, names: &mut Vec<String>) {
    match pattern {
        BindingPattern::Identifier(name) => names.push(name.clone()),
        BindingPattern::Target(_) => {}
        BindingPattern::Array(items) => {
            for item in items.iter().flatten() {
                binding_pattern_names(item, names);
            }
        }
        BindingPattern::Object(properties) => {
            for (_, value) in properties {
                binding_pattern_names(value, names);
            }
        }
        BindingPattern::Rest(value) => binding_pattern_names(value, names),
        BindingPattern::Default(value, _) => binding_pattern_names(value, names),
    }
}

/// Converts one element of an assignment pattern, turning `target = default`
/// into a [`BindingPattern::Default`]. Assignment expressions only appear in
/// destructuring *assignments*, where the parser sees `({a: b = 1} = source)`.
fn assignment_value_pattern(expression: Expression) -> JSResult<BindingPattern> {
    match expression {
        Expression::Assignment { left, right } => Ok(BindingPattern::Default(
            Box::new(assignment_binding_pattern(*left)?),
            *right,
        )),
        value => assignment_binding_pattern(value),
    }
}

fn assignment_binding_pattern(expression: Expression) -> JSResult<BindingPattern> {
    match expression {
        Expression::Identifier(name) => Ok(BindingPattern::Identifier(name)),
        target @ Expression::MemberAccess { .. } => Ok(BindingPattern::Target(target)),
        Expression::ArrayLiteral(items) => items
            .into_iter()
            .map(|item| match item {
                // An elision (`[a, , b] = list`) binds nothing.
                Expression::Literal(Literal::Undefined) | Expression::Hole => Ok(None),
                Expression::Spread(value) => Ok(Some(BindingPattern::Rest(Box::new(
                    assignment_binding_pattern(*value)?,
                )))),
                value => Ok(Some(assignment_value_pattern(value)?)),
            })
            .collect::<JSResult<Vec<_>>>()
            .map(BindingPattern::Array),
        Expression::ObjectLiteral(properties) => {
            let mut bindings = Vec::new();
            for property in properties {
                match property {
                    ObjectProperty::Data { key, value } => {
                        bindings.push((PatternKey::Static(key), assignment_value_pattern(value)?));
                    }
                    ObjectProperty::ComputedData { key, value } => {
                        bindings
                            .push((PatternKey::Computed(key), assignment_value_pattern(value)?));
                    }
                    ObjectProperty::Spread(value) => bindings.push((
                        PatternKey::Static(String::new()),
                        BindingPattern::Rest(Box::new(assignment_binding_pattern(value)?)),
                    )),
                    _ => {
                        return Err(JSError::TypeError(
                            "Invalid property in object assignment pattern".to_string(),
                        ));
                    }
                }
            }
            Ok(BindingPattern::Object(bindings))
        }
        target => Err(JSError::TypeError(format!(
            "Invalid destructuring assignment target: {target:?}"
        ))),
    }
}

impl Default for Compiler {
    /// デフォルト実装
    fn default() -> Self {
        Self::new()
    }
}

/// `JSValue` の決定論的ハッシュ（プロセス内の重複検出用）。
fn jsvalue_hash(value: &JSValue) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    let kind = value.clone().kind();
    std::mem::discriminant(&kind).hash(&mut hasher);
    match kind {
        JsValueKind::Undefined | JsValueKind::Null => {}
        JsValueKind::Boolean => value.clone().as_boolean().unwrap().hash(&mut hasher),
        JsValueKind::Number => value
            .clone()
            .as_number()
            .unwrap()
            .to_bits()
            .hash(&mut hasher),
        JsValueKind::BigInt => value.as_bigint().unwrap().hash(&mut hasher),
        JsValueKind::String => value.as_string().unwrap().hash(&mut hasher),
        JsValueKind::Object => {
            let object = value.as_object().unwrap();
            (Rc::as_ptr(&object) as usize as u64).hash(&mut hasher);
        }
        JsValueKind::Function => {
            let f = value.as_function().unwrap();
            (f.identity ^ f.chunk.identity.rotate_left(17)).hash(&mut hasher);
        }
        JsValueKind::ArrowFunction => {
            let f = value.as_arrow_function().unwrap();
            (f.identity ^ f.chunk.identity.rotate_left(17)).hash(&mut hasher);
        }
        JsValueKind::NativeFunction => {
            (value.as_native_function().unwrap() as usize as u64).hash(&mut hasher);
        }
        JsValueKind::BoundFunction => {
            value
                .as_bound_function()
                .unwrap()
                .identity
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 関数本体（ネスト含む）に `arguments` 識別子への参照が含まれるかを判定します。
fn statements_reference_arguments(statements: &[Statement]) -> bool {
    statements.iter().any(statement_references_arguments)
}

fn statement_references_arguments(statement: &Statement) -> bool {
    match statement {
        Statement::Empty => false,
        Statement::Block(body) => statements_reference_arguments(body),
        Statement::Labeled { body, .. } => statement_references_arguments(body),
        Statement::Expression(expr) => {
            expression_references_arguments_slice(std::slice::from_ref(expr))
        }
        Statement::VariableDeclaration { declarations, .. } => declarations
            .iter()
            .any(|(_, init)| init.as_ref().is_some_and(expression_references_arguments)),
        Statement::Return(expr) => expr.as_ref().is_some_and(expression_references_arguments),
        Statement::FunctionDeclaration { body, .. } => statements_reference_arguments(body),
        Statement::If {
            test,
            consequent,
            alternate,
        } => {
            expression_references_arguments(test)
                || statements_reference_arguments(consequent)
                || alternate
                    .as_ref()
                    .is_some_and(|stmts| statements_reference_arguments(stmts))
        }
        Statement::While { test, body } => {
            expression_references_arguments(test) || statements_reference_arguments(body)
        }
        Statement::DoWhile { body, test } => {
            statements_reference_arguments(body) || expression_references_arguments(test)
        }
        Statement::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref()
                .is_some_and(|init| statement_references_arguments(init))
                || test.as_ref().is_some_and(expression_references_arguments)
                || update.iter().any(expression_references_arguments)
                || statements_reference_arguments(body)
        }
        Statement::ForIn { right, body, .. } | Statement::ForOf { right, body, .. } => {
            expression_references_arguments(right) || statements_reference_arguments(body)
        }
        Statement::With { object, body } => {
            expression_references_arguments(object) || statement_references_arguments(body)
        }
        Statement::PatternDeclaration { init, .. } => expression_references_arguments(init),
        Statement::Throw(expr) => expression_references_arguments(expr),
        Statement::Try {
            block,
            handler,
            finalizer,
        } => {
            statements_reference_arguments(block)
                || handler
                    .as_ref()
                    .is_some_and(|(_, stmts)| statements_reference_arguments(stmts))
                || finalizer
                    .as_ref()
                    .is_some_and(|stmts| statements_reference_arguments(stmts))
        }
        Statement::Switch {
            discriminant,
            cases,
        } => {
            expression_references_arguments(discriminant)
                || cases.iter().any(|(test, stmts)| {
                    test.as_ref().is_some_and(expression_references_arguments)
                        || statements_reference_arguments(stmts)
                })
        }
        Statement::Break(_) | Statement::Continue(_) | Statement::Debugger => false,
        Statement::ImportDeclaration { .. } | Statement::ExportAllDeclaration { .. } => false,
        Statement::ExportNamedDeclaration { declaration, .. } => declaration
            .as_ref()
            .is_some_and(|stmt| statement_references_arguments(stmt)),
        Statement::ExportDefaultDeclaration { declaration } => {
            statement_references_arguments(declaration)
        }
    }
}

fn expression_references_arguments_slice(exprs: &[Expression]) -> bool {
    exprs.iter().any(expression_references_arguments)
}

fn expression_references_arguments(expression: &Expression) -> bool {
    match expression {
        Expression::Identifier(name) => name == "arguments",
        Expression::Literal(_)
        | Expression::This
        | Expression::Super
        | Expression::MetaProperty { .. }
        | Expression::Hole => false,
        Expression::Binary { left, right, .. } | Expression::Assignment { left, right, .. } => {
            expression_references_arguments(left) || expression_references_arguments(right)
        }
        Expression::Unary { arg, .. }
        | Expression::Update { arg, .. }
        | Expression::Spread(arg)
        | Expression::Yield { value: arg, .. } => expression_references_arguments(arg),
        Expression::Conditional {
            test,
            consequent,
            alternate,
        } => {
            expression_references_arguments(test)
                || expression_references_arguments(consequent)
                || expression_references_arguments(alternate)
        }
        Expression::Sequence(exprs) => expression_references_arguments_slice(exprs),
        Expression::ArrayLiteral(elements) => expression_references_arguments_slice(elements),
        Expression::TemplateObject { .. } => false,
        Expression::ObjectLiteral(properties) => properties.iter().any(|property| match property {
            ObjectProperty::Data { value, .. } | ObjectProperty::ComputedData { value, .. } => {
                expression_references_arguments(value)
            }
            ObjectProperty::Getter { body, .. } | ObjectProperty::Setter { body, .. } => {
                statements_reference_arguments(body)
            }
            ObjectProperty::Spread(value) => expression_references_arguments(value),
        }),
        Expression::RegExpLiteral { .. } => false,
        Expression::MemberAccess {
            object, property, ..
        }
        | Expression::OptionalMemberAccess {
            object, property, ..
        } => expression_references_arguments(object) || expression_references_arguments(property),
        Expression::Call { callee, args, .. }
        | Expression::OptionalCall { callee, args, .. }
        | Expression::New { callee, args, .. } => {
            expression_references_arguments(callee) || expression_references_arguments_slice(args)
        }
        Expression::Function {
            name: _,
            params: _,
            body,
            is_generator: _,
        }
        | Expression::ArrowFunction { params: _, body } => statements_reference_arguments(body),
        Expression::Class {
            super_class,
            constructor,
            methods,
            fields,
            ..
        } => {
            super_class
                .as_ref()
                .is_some_and(|expr| expression_references_arguments(expr))
                || constructor
                    .as_ref()
                    .is_some_and(|method| statements_reference_arguments(&method.body))
                || methods
                    .iter()
                    .any(|method| statements_reference_arguments(&method.body))
                || fields.iter().any(|field| {
                    field
                        .computed_name
                        .as_ref()
                        .is_some_and(|expr| expression_references_arguments(expr))
                        || field
                            .initializer
                            .as_ref()
                            .is_some_and(expression_references_arguments)
                })
        }
    }
}
