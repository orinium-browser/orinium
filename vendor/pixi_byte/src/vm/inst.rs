use crate::compiler::Opcode;
use crate::intern::NameId;

/// 最適化前の命令表現（後方互換のために残している公開型）。
///
/// VM は現在 [`Opcode`] を直接実行する。[`crate::vm::optimize::optimize`] は
/// `LoadVar` + `GetIndex` を `Opcode::LoadVarGetIndex` に融合するだけで、
/// この型はもう実行経路に現れない。
#[derive(Debug, Clone, PartialEq)]
pub enum VMInst {
    Op(Opcode),
    LoadVarGetIndex(NameId),
}

impl VMInst {
    pub fn from_opcode(op: &Opcode) -> Self {
        VMInst::Op(op.clone())
    }
}
