//! `difflib` Python: SequenceMatcher (Ratcliff/Obershelp) по строкам и unified_diff.

use std::collections::HashMap;

/// Правка: вид, строки «было» и строки «стало».
pub type Op = (&'static str, usize, usize, usize, usize);

type Lines<'a> = &'a [&'a str];

/// `autojunk`: в списках от 200 строк слишком частые строки не служат опорой сравнения.
fn matching_blocks(a: Lines, b: Lines, autojunk: bool) -> Vec<(usize, usize, usize)> {
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, line) in b.iter().enumerate() {
        places.entry(line).or_default().push(j);
    }
    if autojunk && b.len() >= 200 {
        places.retain(|_, p| p.len() <= b.len() / 100 + 1);
    }
    let longest = |alo: usize, ahi: usize, blo: usize, bhi: usize| {
        let (mut i0, mut j0, mut size) = (alo, blo, 0);
        let mut runs: HashMap<usize, usize> = HashMap::new();
        for (i, line) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut next = HashMap::new();
            for &j in places.get(line).into_iter().flatten().skip_while(|j| **j < blo).take_while(|j| **j < bhi) {
                let k = j.checked_sub(1).and_then(|p| runs.get(&p)).copied().unwrap_or(0) + 1;
                next.insert(j, k);
                if k > size {
                    (i0, j0, size) = (i + 1 - k, j + 1 - k, k);
                }
            }
            runs = next;
        }
        while i0 > alo && j0 > blo && a[i0 - 1] == b[j0 - 1] {
            (i0, j0, size) = (i0 - 1, j0 - 1, size + 1);
        }
        while i0 + size < ahi && j0 + size < bhi && a[i0 + size] == b[j0 + size] {
            size += 1;
        }
        (i0, j0, size)
    };
    let (mut queue, mut blocks) = (vec![(0, a.len(), 0, b.len())], vec![]);
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest(alo, ahi, blo, bhi);
        if k == 0 {
            continue;
        }
        blocks.push((i, j, k));
        if alo < i && blo < j {
            queue.push((alo, i, blo, j));
        }
        if i + k < ahi && j + k < bhi {
            queue.push((i + k, ahi, j + k, bhi));
        }
    }
    blocks.sort_unstable();
    let mut out: Vec<(usize, usize, usize)> = vec![];
    for (i, j, k) in blocks {
        match out.last_mut() {
            Some(p) if p.0 + p.2 == i && p.1 + p.2 == j => p.2 += k,
            _ => out.push((i, j, k)),
        }
    }
    out.push((a.len(), b.len(), 0));
    out
}

pub fn opcodes(a: Lines, b: Lines, autojunk: bool) -> Vec<Op> {
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    for (ai, bj, size) in matching_blocks(a, b, autojunk) {
        match (i < ai, j < bj) {
            (true, true) => out.push(("replace", i, ai, j, bj)),
            (true, false) => out.push(("delete", i, ai, j, bj)),
            (false, true) => out.push(("insert", i, ai, j, bj)),
            _ => {}
        }
        (i, j) = (ai + size, bj + size);
        if size > 0 {
            out.push(("equal", ai, i, bj, j));
        }
    }
    out
}

/// Правки с тремя строками окружения; далёкие друг от друга — отдельными частями.
fn grouped(mut codes: Vec<Op>) -> Vec<Vec<Op>> {
    const N: usize = 3;
    if let Some(c) = codes.first_mut().filter(|c| c.0 == "equal") {
        (c.1, c.3) = (c.1.max(c.2.saturating_sub(N)), c.3.max(c.4.saturating_sub(N)));
    }
    if let Some(c) = codes.last_mut().filter(|c| c.0 == "equal") {
        (c.2, c.4) = (c.2.min(c.1 + N), c.4.min(c.3 + N));
    }
    let (mut groups, mut group) = (vec![], vec![]);
    for (tag, mut i1, i2, mut j1, j2) in codes {
        if tag == "equal" && i2 - i1 > 2 * N {
            group.push((tag, i1, i2.min(i1 + N), j1, j2.min(j1 + N)));
            groups.push(std::mem::take(&mut group));
            (i1, j1) = (i1.max(i2.saturating_sub(N)), j1.max(j2.saturating_sub(N)));
        }
        group.push((tag, i1, i2, j1, j2));
    }
    if !matches!(group[..], [] | [("equal", ..)]) {
        groups.push(group);
    }
    groups
}

fn range(from: usize, to: usize) -> String {
    match to - from {
        1 => (from + 1).to_string(),
        0 => format!("{from},0"),
        n => format!("{},{n}", from + 1),
    }
}

/// `"\n".join(difflib.unified_diff(a, b, fromfile="было", tofile="стало", lineterm=""))`.
pub fn unified(a: Lines, b: Lines) -> String {
    let mut out: Vec<String> = vec![];
    for group in grouped(opcodes(a, b, true)) {
        if out.is_empty() {
            out.extend(["--- было".into(), "+++ стало".into()]);
        }
        let (first, last) = (group[0], group[group.len() - 1]);
        out.push(format!("@@ -{} +{} @@", range(first.1, last.2), range(first.3, last.4)));
        for (tag, i1, i2, j1, j2) in group {
            if tag == "equal" {
                out.extend(a[i1..i2].iter().map(|l| format!(" {l}")));
            } else {
                out.extend(a[i1..i2].iter().map(|l| format!("-{l}")));
                out.extend(b[j1..j2].iter().map(|l| format!("+{l}")));
            }
        }
    }
    out.join("\n")
}
