//! JavaScript オブジェクト表現
//!
//! `JSObject` はプロパティマップとプロトタイプチェーンを管理します。
//! 配列は通常のプロパティマップとは別に、密な要素ストレージ
//! （`elements`）を持つことができます。これにより配列リテラルなどの
//! 生成コスト（要素ごとの String キー / ハッシュ / Property 生成）を
//! 回避できます。

use super::JSValue;
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::rc::Rc;

/// Property name used by host objects to handle otherwise missing reads.
pub const HOST_GET_PROPERTY: &str = "__host_get_property__";

/// Property name used by host objects to handle otherwise missing writes.
pub const HOST_SET_PROPERTY: &str = "__host_set_property__";

/// Property name used by host constructors to implement `instanceof`.
pub const HOST_HAS_INSTANCE: &str = "__host_has_instance__";

/// 正準な配列インデックス（`"0"` から `"4294967294"` まで・先頭ゼロなし）なら
/// その index を返します。それ以外は `None` を返します。
///
/// 旧実装は `key != index.to_string()` の比較で `String` を一時生成していたが、
/// 配列の get/set で毎回呼ばれるため、比較を 10 進桁の走査に置き換えて
/// アロケーションを完全に排除した。
pub(crate) fn canonical_array_index(key: &str) -> Option<usize> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return None;
    }
    // "01" のような先頭ゼロ付き文字列は配列インデックスとして扱わない
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let mut index: u32 = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        index = index.checked_mul(10)?.checked_add((byte - b'0') as u32)?;
    }
    if index == u32::MAX {
        return None;
    }
    Some(index as usize)
}

/// `index` が正準な配列インデックスとして表現できるなら `Some(u32)`、
/// それ以外（`u32` 超過・`4294967295`）は `None`。
fn canonical_index_u32(index: usize) -> Option<u32> {
    let index = u32::try_from(index).ok()?;
    (index != u32::MAX).then_some(index)
}

/// 正準な配列インデックス文字列（先頭ゼロなしの 10 進表記）をスタック上の
/// バッファへ書き込み、借用として返す。アロケーションは発生しない。
/// `buffer` は u32::MAX（10 桁）を格納できる大きさが必要。
fn format_index_key(index: u32, buffer: &mut [u8; 10]) -> &str {
    let mut end = buffer.len();
    let mut value = index;
    loop {
        end -= 1;
        buffer[end] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    // バッファ内は常に ASCII 10 進数なので from_utf8 は失敗しない
    std::str::from_utf8(&buffer[end..]).unwrap()
}

/// 配列の要素ストレージ。
///
/// `length` は配列の論理的な長さ。要素は **`Vec`（密）** に持ち、`delete` で
/// 空いたスロットは `None`（穴）として残す。密な配列（配列リテラル、`split`、
/// `push` で伸びる配列）では、以前の `FxHashMap<u32, JSValue>` より桁違いに
/// 安い（ハッシュ計算も再ハッシュもない）。
///
/// `dense` の範囲を超えた非連番の書き込みは `sparse` マップに保持し、
/// 巨大なインデックスへの代入で `Vec` を爆発させない。
#[derive(Debug, Clone)]
pub struct ArrayStorage {
    /// 配列の論理的な長さ（`0 <= length <= u32::MAX`）
    length: u32,
    /// `0..dense.len()` の要素。`None` は穴（値が `undefined` でも `Some` なら存在）。
    dense: Vec<Option<JSValue>>,
    /// `dense` の範囲より十分に大きいインデックスの要素（疎な配列）。
    sparse: FxHashMap<u32, JSValue>,
}

impl ArrayStorage {
    pub fn new() -> Self {
        Self {
            length: 0,
            dense: Vec::new(),
            sparse: FxHashMap::default(),
        }
    }

    /// 要素数が既知のときに、再確保なしで埋められるストレージを作る。
    /// 配列リテラルや `split` のように一度に大量の要素を入れる経路で効く。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            length: 0,
            dense: Vec::with_capacity(capacity),
            sparse: FxHashMap::default(),
        }
    }

    /// length を変更する。縮小時は範囲外の要素を削除するが、
    /// 拡張時は要素ストレージを拡張しない。
    pub fn set_length(&mut self, new_length: u32) {
        if new_length < self.length {
            let new_length = new_length as usize;
            if self.dense.len() > new_length {
                self.dense.truncate(new_length);
            }
            self.sparse
                .retain(|&index, _| (index as usize) < new_length);
        }
        self.length = new_length;
    }

    /// インデックス `index` の要素を取得する。存在しない場合は `None`（穴）。
    pub fn get(&self, index: u32) -> Option<&JSValue> {
        match self.dense.get(index as usize) {
            Some(slot) => slot.as_ref(),
            None => self.sparse.get(&index),
        }
    }

    /// インデックス `index` に値を設定する。
    /// `index >= length` の場合は `length` を `index + 1` に更新する。
    pub fn set(&mut self, index: u32, value: JSValue) {
        let position = index as usize;
        if position < self.dense.len() {
            self.dense[position] = Some(value);
            self.drop_sparse(index);
        } else if position == self.dense.len() {
            self.dense.push(Some(value));
            self.drop_sparse(index);
        } else {
            self.sparse.insert(index, value);
        }
        if index >= self.length {
            self.length = index + 1;
        }
    }

    fn drop_sparse(&mut self, index: u32) {
        if !self.sparse.is_empty() {
            self.sparse.remove(&index);
        }
    }

    /// インデックス `index` の要素を削除する。
    pub fn delete(&mut self, index: u32) -> bool {
        let position = index as usize;
        if position < self.dense.len() {
            let existed = self.dense[position].take().is_some();
            // 末尾にできた穴は切り詰める（削除を繰り返しても `Vec` が伸びたままにならない）
            while matches!(self.dense.last(), Some(None)) {
                self.dense.pop();
            }
            return existed;
        }
        self.sparse.remove(&index).is_some()
    }

    /// インデックス `index` の要素が存在するか。
    pub fn contains(&self, index: u32) -> bool {
        match self.dense.get(index as usize) {
            Some(slot) => slot.is_some(),
            None => self.sparse.contains_key(&index),
        }
    }

    /// 実際に存在する要素のインデックス（昇順）。
    pub fn indices(&self) -> Vec<u32> {
        let dense: Vec<u32> = self
            .dense
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| slot.as_ref().map(|_| index as u32))
            .collect();
        let mut sparse: Vec<u32> = self.sparse.keys().copied().collect();
        sparse.sort_unstable();
        let mut indices = Vec::with_capacity(dense.len() + sparse.len());
        let (mut di, mut si) = (0, 0);
        while di < dense.len() && si < sparse.len() {
            if dense[di] < sparse[si] {
                indices.push(dense[di]);
                di += 1;
            } else {
                indices.push(sparse[si]);
                si += 1;
            }
        }
        indices.extend_from_slice(&dense[di..]);
        indices.extend_from_slice(&sparse[si..]);
        indices
    }
}

impl Default for ArrayStorage {
    fn default() -> Self {
        Self::new()
    }
}

/// JavaScript オブジェクトの内部表現
#[derive(Debug)]
pub struct JSObject {
    /// プロパティマップ
    properties: Rc<RefCell<FxHashMap<String, Property>>>,
    /// 配列要素ストレージ（配列のみ `Some`）。
    ///
    /// `elements` は配列インデックスをキーとした要素ストレージを表し、
    /// マップに存在すること自体が「要素あり」を意味し、値が `undefined`
    /// でも穴とは見なさない。不在は穴（`delete arr[i]` 後など）を表す。
    /// プロパティマップを優先するため、`defineProperty` 等で上書きされた要素も正しく扱える。
    elements: Option<Rc<RefCell<ArrayStorage>>>,
    /// プロトタイプチェーン（__proto__）
    prototype: Option<Rc<RefCell<JSObject>>>,
    /// `false` means an ordinary object whose implicit prototype is supplied
    /// by the VM. `true` preserves an explicitly supplied prototype, including
    /// the null prototype created by `Object.create(null)`.
    prototype_is_explicit: bool,
    /// オブジェクトが拡張可能か（Object.preventExtensions/Seal/Freeze に影響）
    extensible: bool,
    /// ArrayBuffer / TypedArray のバッファ用バイナリデータ。
    /// 通常オブジェクトでは None。
    binary_data: Option<Rc<RefCell<Vec<u8>>>>,
}

/// プロパティディスクリプタ
#[derive(Debug, Clone)]
pub struct Property {
    /// データプロパティの値
    pub value: JSValue,
    /// 列挙可能かどうか
    pub enumerable: bool,
    /// 書き込み可能かどうか
    pub writable: bool,
    /// 設定変更可能かどうか
    pub configurable: bool,
    /// アクセサの getter（あれば関数オブジェクト）
    pub getter: Option<JSValue>,
    /// アクセサの setter（あれば関数オブジェクト）
    pub setter: Option<JSValue>,
}

impl Property {
    /// データプロパティを作成（デフォルト設定）
    pub fn data(value: JSValue) -> Self {
        Self {
            value,
            enumerable: true,
            writable: true,
            configurable: true,
            getter: None,
            setter: None,
        }
    }

    /// 読み取り専用プロパティを作成
    pub fn read_only(value: JSValue) -> Self {
        Self {
            value,
            enumerable: true,
            writable: false,
            configurable: false,
            getter: None,
            setter: None,
        }
    }
}

/// Clone は新しい JSObject を作らないと同様に、内部の `Rc` を共有する。
/// ライブ数カウンタのために手動実装する。
impl Clone for JSObject {
    fn clone(&self) -> Self {
        crate::census::object_created();
        Self {
            properties: Rc::clone(&self.properties),
            elements: self.elements.as_ref().map(Rc::clone),
            prototype: self.prototype.as_ref().map(Rc::clone),
            prototype_is_explicit: self.prototype_is_explicit,
            extensible: self.extensible,
            binary_data: self.binary_data.as_ref().map(Rc::clone),
        }
    }
}

impl Drop for JSObject {
    fn drop(&mut self) {
        crate::census::object_dropped();
    }
}

impl JSObject {
    /// 新しい空の JSObject を作成します。
    pub fn new() -> Self {
        crate::census::object_created();
        Self {
            properties: Rc::new(RefCell::new(FxHashMap::default())),
            elements: None,
            prototype: None,
            prototype_is_explicit: false,
            extensible: true,
            binary_data: None,
        }
    }

    /// プロトタイプを指定してオブジェクトを作成します。
    pub fn with_prototype(prototype: Option<Rc<RefCell<JSObject>>>) -> Self {
        crate::census::object_created();
        Self {
            properties: Rc::new(RefCell::new(FxHashMap::default())),
            elements: None,
            prototype,
            prototype_is_explicit: true,
            extensible: true,
            binary_data: None,
        }
    }

    /// プロトタイプを指定し、プロパティマップの容量を確保して作成します。
    ///
    /// 関数オブジェクトのように生成直後に既知の個数のプロパティを定義する
    /// 場合、再ハッシュによる複数回の確保を避けられます。
    pub fn with_prototype_capacity(
        prototype: Option<Rc<RefCell<JSObject>>>,
        capacity: usize,
    ) -> Self {
        crate::census::object_created();
        Self {
            properties: Rc::new(RefCell::new(FxHashMap::with_capacity_and_hasher(
                capacity,
                Default::default(),
            ))),
            elements: None,
            prototype,
            prototype_is_explicit: true,
            extensible: true,
            binary_data: None,
        }
    }

    /// 密な要素ベクトルを持つオブジェクト（配列）を作成します。
    ///
    /// 要素はプロパティマップへ展開せず、そのまま要素ストレージへ移します。
    /// 配列リテラル等の生成で、要素ごとの String キー生成・ハッシュ・Property
    /// 生成が不要になり、O(n) の move だけで済みます。
    pub fn with_elements(elements: Vec<JSValue>) -> Self {
        crate::census::object_created();
        let length = elements.len() as u32;
        let mut storage = ArrayStorage::with_capacity(elements.len());
        for (index, value) in elements.into_iter().enumerate() {
            storage.set(index as u32, value);
        }
        debug_assert_eq!(storage.length, length);
        Self {
            properties: Rc::new(RefCell::new(FxHashMap::default())),
            elements: Some(Rc::new(RefCell::new(storage))),
            prototype: None,
            prototype_is_explicit: false,
            extensible: true,
            binary_data: None,
        }
    }

    /// Whether this object is an array (has dense element storage).
    ///
    /// Arrays keep no `length` entry in the property map: it is synthesised
    /// from `elements.len()`, so creating an array literal allocates no
    /// `HashMap` entries at all.
    pub fn is_array(&self) -> bool {
        self.elements.is_some()
    }

    fn array_length(&self) -> Option<usize> {
        self.elements
            .as_ref()
            .map(|elements| elements.borrow().length as usize)
    }

    /// Resize the dense element storage (array `length` write).
    fn set_array_length(&mut self, length: u32) -> bool {
        let Some(elements) = &self.elements else {
            return false;
        };
        elements.borrow_mut().set_length(length);
        true
    }

    /// Synthesised descriptor for the `length` own property of an array.
    fn array_length_descriptor(&self) -> Option<Property> {
        Some(Property {
            value: JSValue::from_number(self.array_length()? as f64),
            enumerable: false,
            writable: true,
            configurable: false,
            getter: None,
            setter: None,
        })
    }

    /// 配列要素ストレージから、正準配列インデックスのプロパティディスクリプタを
    /// 合成します（要素は writable / enumerable / configurable すべて true）。
    fn element_property_descriptor(&self, key: &str) -> Option<Property> {
        if let Some(index) = canonical_array_index(key)
            && let Some(elements) = &self.elements
        {
            let elements = elements.borrow();
            if let Some(value) = elements.get(index as u32) {
                return Some(Property::data(value.clone()));
            }
        }
        None
    }

    /// 指定したキーのプロパティを取得します。プロトタイプチェーンを辿ります。
    pub fn get(&self, key: &str) -> JSValue {
        // 自身のプロパティを検索
        if let Some(prop) = self.properties.borrow().get(key) {
            return prop.value.clone();
        }

        if key == "length"
            && let Some(length) = self.array_length()
        {
            return JSValue::from_number(length as f64);
        }

        // 配列要素を検索（存在しないインデックスは穴として undefined を返す）
        if let Some(index) = canonical_array_index(key)
            && let Some(elements) = &self.elements
            && let Some(element) = elements.borrow().get(index as u32)
        {
            return element.clone();
        }

        // プロトタイプチェーンを辿る
        if let Some(ref proto) = self.prototype {
            return proto.borrow().get(key);
        }

        JSValue::undefined()
    }

    /// 配列インデックスで要素を取得します（`get` と同じセマンティクス）。
    ///
    /// キー文字列（`index.to_string()`）を作らずに要素ストレージへ直接アクセスするため、
    /// 配列要素を走査するホットパス（`map` / `forEach` / VM の配列 opcode 等）で
    /// アロケーションが発生しない。
    pub fn get_index(&self, index: usize) -> JSValue {
        if canonical_index_u32(index).is_none() {
            return self.get(&index.to_string());
        }
        // defineProperty 等でプロパティマップに定義された要素キーを優先する
        if let Some(index32) = canonical_index_u32(index) {
            let mut buffer = [0u8; 10];
            let key = format_index_key(index32, &mut buffer);
            if let Some(prop) = self.properties.borrow().get(key) {
                return prop.value.clone();
            }
        }
        if let Some(elements) = &self.elements
            && let Some(value) = elements.borrow().get(index as u32)
        {
            return value.clone();
        }
        // プロトタイプチェーンを辿る
        if let Some(ref proto) = self.prototype {
            return proto.borrow().get_index(index);
        }
        JSValue::undefined()
    }

    /// 配列インデックスに値を設定します（`set` と同じセマンティクス）。
    ///
    /// `set` は `String` キーを要求するため、要素ごとに `index.to_string()` が
    /// 必要だったが、ここではスタックバッファ + 要素ストレージ直接書き込みで
    /// アロケーションなしに済ませる。
    pub fn set_index(&mut self, index: usize, value: JSValue) -> bool {
        let Some(elements) = &self.elements else {
            return self.set(index.to_string(), value);
        };
        // defineProperty 等でプロパティマップに定義された要素キーは尊重する
        if let Some(index32) = canonical_index_u32(index) {
            let mut buffer = [0u8; 10];
            let key = format_index_key(index32, &mut buffer);
            if self.properties.borrow().contains_key(key) {
                return self.set(key.to_string(), value);
            }
        } else {
            return self.set(index.to_string(), value);
        }
        let mut elements = elements.borrow_mut();
        if !self.extensible && !elements.contains(index as u32) {
            return false;
        }
        elements.set(index as u32, value);
        true
    }

    /// 配列インデックスが存在するか（プロトタイプチェーン含む）。
    pub fn has_index(&self, index: usize) -> bool {
        if canonical_index_u32(index).is_none() {
            return self.has_property(&index.to_string());
        }
        if let Some(index32) = canonical_index_u32(index) {
            let mut buffer = [0u8; 10];
            let key = format_index_key(index32, &mut buffer);
            if self.properties.borrow().contains_key(key) {
                return true;
            }
        }
        if let Some(elements) = &self.elements
            && elements.borrow().contains(index as u32)
        {
            return true;
        }
        if let Some(ref proto) = self.prototype {
            return proto.borrow().has_index(index);
        }
        false
    }

    /// 指定したキーに値を設定します。既存のデータプロパティが writable でない場合は false を返します。
    ///
    /// キー文字列をすでに借用で持っている呼び出し側（VM のプロパティ書き込み）は
    /// [`JSObject::set_str`] を使う。既存キーの更新では `String` を確保しない。
    pub fn set(&mut self, key: String, value: JSValue) -> bool {
        self.set_str(&key, value)
    }

    /// [`JSObject::set`] の `&str` 版。
    ///
    /// 既存プロパティの更新はハッシュ探索のみで済み、`String` を複製しない。
    /// 新しいキーを追加するときだけ所有権を得るために確保する。
    pub fn set_str(&mut self, key: &str, value: JSValue) -> bool {
        // 既存のプロパティを確認（defineProperty 等で上書きされた要素もここで優先される）
        if let Some(prop) = self.properties.borrow_mut().get_mut(key) {
            if !prop.writable {
                return false; // 書き込み不可
            }
            prop.value = value;
            return true;
        }

        if key == "length" && self.is_array() {
            let raw = value.to_number();
            if !raw.is_finite() || raw < 0.0 || raw.fract() != 0.0 || raw > u32::MAX as f64 {
                return false;
            }
            return self.set_array_length(raw as u32);
        }

        // 配列要素ストレージへの書き込み
        if let Some(index) = canonical_array_index(key)
            && let Some(elements) = &self.elements
        {
            let mut elements = elements.borrow_mut();
            if !self.extensible && !elements.contains(index as u32) {
                return false;
            }
            elements.set(index as u32, value);
            return true;
        }

        // 新しいプロパティの追加は extensible を尊重
        if !self.extensible {
            return false;
        }

        self.properties
            .borrow_mut()
            .insert(key.to_owned(), Property::data(value));
        true
    }

    /// 自身のプロパティのみを確認します。
    pub fn has_own_property(&self, key: &str) -> bool {
        if self.properties.borrow().contains_key(key) {
            return true;
        }
        if key == "length" && self.is_array() {
            return true;
        }
        if let Some(index) = canonical_array_index(key)
            && let Some(elements) = &self.elements
            && elements.borrow().contains(index as u32)
        {
            return true;
        }
        false
    }

    /// プロパティが存在するか（プロトタイプチェーン含む）
    pub fn has_property(&self, key: &str) -> bool {
        if self.has_own_property(key) {
            return true;
        }

        if let Some(ref proto) = self.prototype {
            return proto.borrow().has_property(key);
        }

        false
    }

    /// プロパティを削除します。non-configurable の場合は削除に失敗します。
    /// Releases spare capacity in the property map.
    ///
    /// Used after bulk deletion (e.g. a settled promise dropping its reaction
    /// bookkeeping), where the emptied table would otherwise keep the memory of
    /// thousands of properties alive.
    pub fn shrink_properties(&mut self) {
        self.properties.borrow_mut().shrink_to_fit();
    }

    pub fn delete(&mut self, key: &str) -> bool {
        if key == "length" && self.is_array() {
            // Array `length` is non-configurable.
            return false;
        }
        if let Some(prop) = self.properties.borrow().get(key)
            && !prop.configurable
        {
            return false; // 設定変更不可
        }

        if self.properties.borrow_mut().remove(key).is_some() {
            // defineProperty 等でプロパティマップに移された配列要素も、
            // delete 後はマップと同じく「穴」として扱う（古い要素の復活を防ぐ）
            if let Some(index) = canonical_array_index(key)
                && let Some(elements) = &self.elements
            {
                elements.borrow_mut().delete(index as u32);
            }
            return true;
        }

        // 配列要素はマップから削除
        if let Some(index) = canonical_array_index(key)
            && let Some(elements) = &self.elements
        {
            elements.borrow_mut().delete(index as u32);
        }

        true
    }

    /// 配列インデックスの要素を削除します（`delete` と同じセマンティクス）。
    pub fn delete_index(&mut self, index: usize) -> bool {
        if canonical_index_u32(index).is_none() {
            return self.delete(&index.to_string());
        }
        if let Some(index32) = canonical_index_u32(index) {
            let mut buffer = [0u8; 10];
            let key = format_index_key(index32, &mut buffer);
            // 借用をスコープで切ってから borrow_mut する（RefCell の二重借用を避ける）
            let configurable = {
                let properties = self.properties.borrow();
                properties.get(key).map(|prop| prop.configurable)
            };
            match configurable {
                Some(false) => return false,
                Some(true) => {
                    self.properties.borrow_mut().remove(key);
                    if let Some(elements) = &self.elements {
                        elements.borrow_mut().delete(index as u32);
                    }
                    return true;
                }
                None => {}
            }
        }
        if let Some(elements) = &self.elements {
            elements.borrow_mut().delete(index as u32);
        }
        true
    }

    /// オブジェクトの拡張を禁止する
    pub fn prevent_extensions(&mut self) {
        self.extensible = false;
    }

    /// 現在拡張可能かどうかを返す
    pub fn is_extensible(&self) -> bool {
        self.extensible
    }

    /// バイナリバッファを設定する（ArrayBuffer / TypedArray 用）。
    pub fn set_binary_data(&mut self, data: Vec<u8>) {
        self.binary_data = Some(Rc::new(RefCell::new(data)));
    }

    /// バイナリバッファへの参照を返す。
    pub fn get_binary_data(&self) -> Option<Rc<RefCell<Vec<u8>>>> {
        self.binary_data.as_ref().map(Rc::clone)
    }

    /// バイナリバッファの長さを返す。
    pub fn binary_data_len(&self) -> usize {
        self.binary_data
            .as_ref()
            .map(|d| d.borrow().len())
            .unwrap_or(0)
    }

    /// プロトタイプを取得します（クローンを返します）。
    pub fn get_prototype(&self) -> Option<Rc<RefCell<JSObject>>> {
        self.prototype.clone()
    }

    /// プロトタイプを設定します。注意: 循環チェックは行いません。
    pub fn set_prototype(&mut self, prototype: Option<Rc<RefCell<JSObject>>>) {
        self.prototype = prototype;
        self.prototype_is_explicit = true;
    }

    pub fn has_explicit_prototype(&self) -> bool {
        self.prototype_is_explicit
    }

    /// 列挙可能なプロパティキーを取得します。
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .properties
            .borrow()
            .iter()
            .filter(|(_, prop)| prop.enumerable)
            .map(|(key, _)| key.clone())
            .collect();
        // 配列要素はプロパティマップに無いものだけ追加する（上書き済み要素の二重列挙を防ぐ）
        if let Some(elements) = &self.elements {
            let indices = elements.borrow().indices();
            let props = self.properties.borrow();
            for index in indices {
                // キー文字列は contains_key と push で共通利用（二重アロケーションを回避）
                let key = index.to_string();
                if !props.contains_key(&key) {
                    keys.push(key);
                }
            }
        }
        keys
    }

    /// 文字列のown property名を列挙可能性に関係なく取得します。
    pub fn own_property_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.properties.borrow().keys().cloned().collect();
        if self.is_array() {
            names.push("length".to_string());
        }
        if let Some(elements) = &self.elements {
            let indices = elements.borrow().indices();
            let props = self.properties.borrow();
            for index in indices {
                // キー文字列は contains_key と push で共通利用（二重アロケーションを回避）
                let key = index.to_string();
                if !props.contains_key(&key) {
                    names.push(key);
                }
            }
        }
        names
    }

    /// Returns enumerable string keys from this object and its prototype chain.
    pub fn enumerable_keys(&self) -> Vec<String> {
        let mut keys = self.keys();
        if let Some(prototype) = &self.prototype {
            for key in prototype.borrow().enumerable_keys() {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        keys
    }

    /// 指定されたプロパティディスクリプタでプロパティを定義します。
    ///
    /// ディスクリプタは部分的に指定されることがあり、未指定属性は既存のプロパティから継承されます。
    pub fn define_property(&mut self, key: String, property: Property) -> bool {
        if key == "length" && self.is_array() {
            let raw = property.value.to_number();
            if !raw.is_finite() || raw < 0.0 || raw.fract() != 0.0 || raw > u32::MAX as f64 {
                return false;
            }
            return self.set_array_length(raw as u32);
        }
        // New properties cannot be added
        if !self.extensible && !self.has_own_property(&key) {
            return false;
        }

        // Non-configurable property cannot be redefined
        if let Some(old) = self.properties.borrow().get(&key)
            && !old.configurable
        {
            return false;
        }

        self.properties.borrow_mut().insert(key, property);

        true
    }

    /// 指定された descriptor object からプロパティ定義を行います。
    /// 簡易 ECMAScript 互換の振る舞いを模倣します。
    pub fn define_property_descriptor(&mut self, key: String, desc_obj: Rc<RefCell<JSObject>>) {
        // check existing property（配列要素は合成ディスクリプタとして既存扱いにする）
        let existing = self
            .properties
            .borrow()
            .get(&key)
            .cloned()
            .or_else(|| self.element_property_descriptor(&key));

        // helper to check whether descriptor has own property
        let has = |name: &str| desc_obj.borrow().has_own_property(name);

        // Determine if accessor descriptor
        let is_accessor = has("get") || has("set");

        if is_accessor {
            // Accessor descriptor
            let getter = if has("get") {
                let g = desc_obj.borrow().get("get");
                match g {
                    g if g.clone().is_undefined() => None,
                    v => Some(v),
                }
            } else {
                existing.as_ref().and_then(|p| p.getter.clone())
            };

            let setter = if has("set") {
                let s = desc_obj.borrow().get("set");
                match s {
                    s if s.clone().is_undefined() => None,
                    v => Some(v),
                }
            } else {
                existing.as_ref().and_then(|p| p.setter.clone())
            };

            let enumerable = if has("enumerable") {
                desc_obj.borrow().get("enumerable").to_boolean()
            } else {
                existing.as_ref().map(|p| p.enumerable).unwrap_or(false)
            };

            let configurable = if has("configurable") {
                desc_obj.borrow().get("configurable").to_boolean()
            } else {
                existing.as_ref().map(|p| p.configurable).unwrap_or(false)
            };

            let property = Property {
                value: JSValue::undefined(),
                enumerable,
                writable: false,
                configurable,
                getter,
                setter,
            };

            self.properties.borrow_mut().insert(key, property);
        } else {
            // Data descriptor
            let value = if has("value") {
                desc_obj.borrow().get("value")
            } else {
                existing
                    .as_ref()
                    .map(|p| p.value.clone())
                    .unwrap_or_else(JSValue::undefined)
            };

            let writable = if has("writable") {
                desc_obj.borrow().get("writable").to_boolean()
            } else {
                existing.as_ref().map(|p| p.writable).unwrap_or(false)
            };

            let enumerable = if has("enumerable") {
                desc_obj.borrow().get("enumerable").to_boolean()
            } else {
                existing.as_ref().map(|p| p.enumerable).unwrap_or(false)
            };

            let configurable = if has("configurable") {
                desc_obj.borrow().get("configurable").to_boolean()
            } else {
                existing.as_ref().map(|p| p.configurable).unwrap_or(false)
            };

            let property = Property {
                value,
                enumerable,
                writable,
                configurable,
                getter: None,
                setter: None,
            };

            self.properties.borrow_mut().insert(key, property);
        }
    }

    /// プロパティディスクリプタを取得します（own property のみ）。
    pub fn get_property_descriptor(&self, key: &str) -> Option<Property> {
        if let Some(prop) = self.properties.borrow().get(key) {
            return Some(prop.clone());
        }
        if key == "length" {
            return self.array_length_descriptor();
        }
        self.element_property_descriptor(key)
    }

    /// 自身とプロトタイプチェーンを 1 パスで辿り、最初に見つかった
    /// プロパティディスクリプタを返します。
    ///
    /// [`JSObject::get_property_descriptor`] + 継承チェーンの再探索を分けて
    /// 行うと、1 回のプロパティ読みでハッシュマップを 3〜4 回引くことになる。
    pub fn lookup_property_descriptor(&self, key: &str) -> Option<Property> {
        let own = {
            let properties = self.properties.borrow();
            properties.get(key).cloned()
        };
        if let Some(prop) = own {
            return Some(prop);
        }
        if key == "length"
            && let Some(descriptor) = self.array_length_descriptor()
        {
            return Some(descriptor);
        }
        if let Some(prop) = self.element_property_descriptor(key) {
            return Some(prop);
        }
        match &self.prototype {
            Some(prototype) => prototype.borrow().lookup_property_descriptor(key),
            None => None,
        }
    }

    /// Value of own property `key` (clone), if present.
    ///
    /// Unlike [`JSObject::get`] it does not walk the prototype chain, so it
    /// reports only engine-created slots such as `__call__`.
    pub(crate) fn own_property_value(&self, key: &str) -> Option<JSValue> {
        self.properties
            .borrow()
            .get(key)
            .map(|property| property.value.clone())
    }

    /// Number of this object's own data properties whose value is `value`.
    ///
    /// The VM uses it to tell the references a materialized function object
    /// holds to its function value (`__call__` and `prototype.constructor`) from
    /// references that JavaScript code can still reach.
    pub(crate) fn reference_count_in_properties(&self, value: &JSValue) -> usize {
        self.properties
            .borrow()
            .values()
            .filter(|property| property.value.same_reference(value))
            .count()
    }

    pub fn dump_properties(&self) {
        let props = self.properties.borrow();

        for (key, value) in props.iter() {
            println!("{key}: {value:?}");
        }
    }
}

impl Default for JSObject {
    fn default() -> Self {
        Self::new()
    }
}
