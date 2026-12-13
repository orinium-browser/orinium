use crate::compiler::Opcode;

/// 命令列を最適化する（ジャンプ先の再マップと、`LoadVar` + `GetIndex` の融合）。
///
/// 命令列は [`crate::compiler::BytecodeChunk::optimized_code`] でチャンクごとに
/// 1 度だけ最適化されるので、ここでの確保は実行ごとには発生しない。
pub fn optimize(code: &mut Vec<Opcode>) {
    let old_len = code.len();
    if old_len == 0 {
        return;
    }
    let mut map = vec![0usize; old_len + 1];
    let mut out = Vec::with_capacity(old_len);
    let mut i = 0;
    while i < old_len {
        map[i] = out.len();
        if i + 1 < old_len
            && let (Opcode::LoadVar(name), Opcode::GetIndex) = (&code[i], &code[i + 1])
        {
            out.push(Opcode::LoadVarGetIndex(*name));
            map[i + 1] = out.len() - 1;
            i += 2;
            continue;
        }
        out.push(code[i].clone());
        i += 1;
    }
    map[old_len] = out.len();
    for j in 1..=old_len {
        if j < old_len && map[j] < map[j.saturating_sub(1)] {
            map[j] = map[j - 1];
        }
    }
    let out_len = out.len();
    for op in &mut out {
        *op = op
            .clone()
            .remap_targets(|t| *map.get(t).unwrap_or(&out_len));
    }
    *code = out;
}
