//! `cargo run -p bflink-gguf --example dump -- <model.gguf>` — сводка по модели (только чтение).
use std::collections::BTreeMap;

fn main() {
    let path = std::env::args().nth(1).expect("укажите путь к .gguf");
    let info = bflink_gguf::read_file(path.as_ref()).expect("не удалось прочитать GGUF");
    println!(
        "arch={} name={:?} layers={} experts={} used={} ctx={} tensors={}",
        info.arch(),
        info.name(),
        info.layers(),
        info.experts(),
        info.experts_used(),
        info.ctx_train(),
        info.tensors.len()
    );
    let mut per_type: BTreeMap<u32, usize> = BTreeMap::new();
    for t in &info.tensors {
        *per_type.entry(t.ggml_type).or_default() += 1;
    }
    println!("тензоров по типам ggml: {per_type:?}");
    let exps = info.tensors.iter().filter(|t| t.is_expert_tensor()).count();
    println!("тензоров экспертов (_exps): {exps}");
}
