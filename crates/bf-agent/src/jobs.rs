use crate::{actions::*, metrics::Stats, node::*};
use anyhow::{Result, bail, ensure};
use std::{path::Path, sync::Arc, thread, time::Instant};

fn weight(s: &Stats) -> f32 {
    (s.cores.len() as f32 * (1. - s.load.clamp(0., 100.) / 100.)).max(0.25)
}
fn split(files: &[String], weights: &[f32]) -> Vec<Vec<usize>> {
    let mut batches = vec![vec![]; weights.len()];
    let mut cost = vec![0.; weights.len()];
    let mut sizes: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (i, std::fs::metadata(f).map_or(1, |m| m.len().max(1))))
        .collect();
    sizes.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    for (i, size) in sizes {
        let k = (0..weights.len())
            .min_by(|&a, &b| {
                f32::total_cmp(&cost[a], &cost[b]).then(weights[b].total_cmp(&weights[a]))
            })
            .unwrap();
        batches[k].push(i);
        cost[k] += size as f32 / weights[k];
    }
    batches
}

pub fn batch(
    node: Arc<Node>,
    peers: Vec<Peer>,
    job: Job,
    files: Vec<String>,
    baseline: bool,
) -> Result<String> {
    ensure!(
        !files.is_empty() && !peers.is_empty(),
        "Нужны файлы и исполнители"
    );
    ensure!(
        !baseline || job != Job::External,
        "Для внешних команд сравнение отключено"
    );
    for path in &files {
        ensure!(checked(path)?.is_file(), "Не файл: {path}");
    }
    let start = Instant::now();
    let mut reference = vec![];
    if baseline {
        for f in &files {
            reference.push(local(job, Path::new(f))?);
        }
    }
    let serial = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let mut weights = vec![];
    for &p in &peers {
        let Reply::Stats(s) = node.call(p, Request::Monitor, "")? else {
            bail!("Нет метрик")
        };
        weights.push(weight(&s));
    }
    let batches = split(&files, &weights);
    let mut report = String::new();
    let mut hashes = vec![String::new(); files.len()];
    thread::scope(|scope| -> Result<()> {
        let mut handles = vec![];
        for (p, indices) in peers.into_iter().zip(batches) {
            let node = &node;
            let files = &files;
            report.push_str(&format!("{} · {} файлов\n", p.addr, indices.len()));
            handles.push(scope.spawn(move || -> Result<Vec<(usize, String)>> {
                let mut results = vec![];
                for i in indices {
                    let file = &files[i];
                    let size = std::fs::metadata(file)?.len();
                    let Reply::Ok(hash) = node.call(p, Request::Compute(job, size), file)? else {
                        bail!("Нет результата")
                    };
                    results.push((i, hash));
                }
                Ok(results)
            }));
        }
        for handle in handles {
            for (i, h) in handle
                .join()
                .map_err(|_| anyhow::anyhow!("Ошибка потока"))??
            {
                hashes[i] = h;
            }
        }
        Ok(())
    })?;
    let parallel = start.elapsed().as_secs_f64();
    report.push_str(&format!("По сети {parallel:.4} с\n"));
    if baseline {
        ensure!(hashes == reference, "Результаты различаются");
        report.push_str(&format!(
            "Локально последовательно {serial:.4} с · ускорение {:.3}× · совпадение\n",
            serial / parallel
        ));
    }
    for (h, f) in hashes.iter().zip(files) {
        report.push_str(&format!("{h}  {f}\n"));
    }
    Ok(report)
}
#[test]
fn distribution() {
    let files = vec!["".into(); 12];
    let mut stats = Stats {
        cores: vec![0.; 6],
        ..Default::default()
    };
    let a = weight(&stats);
    stats.load = 50.;
    let r = split(&files, &[a, weight(&stats)]);
    assert_eq!((r[0].len(), r[1].len()), (8, 4));
}
