//! Полнотекстовый индекс вместо SQLite FTS5: токенизатор как `unicode61 remove_diacritics 2` и ранжирование
//! `bm25()` FTS5 (k1 = 1.2, b = 0.75). Индекс держится в памяти и строится из документов раздела при открытии;
//! на диск пишутся только сами документы (через [`crate::Db`]).

use std::collections::{BTreeMap, HashMap};

use unicode_normalization::UnicodeNormalization;

/// Латиница с диакритикой: только её FTS5 `remove_diacritics` сводит к базовой букве (кириллица `й`, `ё` остаётся).
fn latin_with_diacritics(c: char) -> bool {
    matches!(c as u32, 0xC0..=0x24F | 0x1E00..=0x1EFF)
}

fn is_token_char(c: char) -> bool {
    // разделители unicode61 — всё, кроме букв, цифр и символов частного использования
    c.is_alphanumeric() || matches!(c as u32, 0xE000..=0xF8FF)
}

fn fold(c: char, out: &mut String) {
    for l in c.to_lowercase() {
        if latin_with_diacritics(l) {
            for d in std::iter::once(l).nfd() {
                if !unicode_normalization::char::is_combining_mark(d) {
                    out.push(d);
                }
            }
        } else {
            out.push(l);
        }
    }
}

/// Токены текста: подряд идущие буквы и цифры, в нижнем регистре, без латинской диакритики.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for c in text.chars() {
        if is_token_char(c) {
            fold(c, &mut cur);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Терм запроса: слово или префикс (`слово*` в FTS5).
#[derive(Clone, Debug, PartialEq)]
pub struct Term {
    pub text: String,
    pub prefix: bool,
}

/// Как сочетать термы: все (неявный AND FTS5) или любой (OR).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    All,
    Any,
}

/// Термы из строки пользователя: каждое слово — отдельный терм; `*` на конце — префикс.
pub fn terms(query: &str) -> Vec<Term> {
    let mut out = vec![];
    for raw in query.split_whitespace() {
        let prefix = raw.ends_with('*');
        let toks = tokenize(raw);
        let n = toks.len();
        for (i, t) in toks.into_iter().enumerate() {
            out.push(Term {
                text: t,
                prefix: prefix && i + 1 == n,
            });
        }
    }
    out
}

#[derive(Default)]
pub struct Index {
    /// документ -> длина в токенах
    docs: HashMap<i64, u32>,
    /// терм -> документ -> частота (BTreeMap: префиксный поиск — диапазон)
    postings: BTreeMap<String, HashMap<i64, u32>>,
    total_len: u64,
}

impl Index {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Добавить (заменить) документ.
    pub fn add(&mut self, id: i64, text: &str) {
        self.remove(id);
        let toks = tokenize(text);
        let mut tf: HashMap<String, u32> = HashMap::new();
        for t in &toks {
            *tf.entry(t.clone()).or_default() += 1;
        }
        for (t, n) in tf {
            self.postings.entry(t).or_default().insert(id, n);
        }
        self.docs.insert(id, toks.len() as u32);
        self.total_len += toks.len() as u64;
    }

    pub fn remove(&mut self, id: i64) {
        let Some(len) = self.docs.remove(&id) else {
            return;
        };
        self.total_len -= len as u64;
        self.postings.retain(|_, m| {
            m.remove(&id);
            !m.is_empty()
        });
    }

    /// Документы терма: точное слово или все слова с префиксом (частоты суммируются).
    fn matches(&self, t: &Term) -> HashMap<i64, u32> {
        if !t.prefix {
            return self.postings.get(&t.text).cloned().unwrap_or_default();
        }
        let mut out: HashMap<i64, u32> = HashMap::new();
        for (k, m) in self.postings.range(t.text.clone()..) {
            if !k.starts_with(&t.text) {
                break;
            }
            for (d, n) in m {
                *out.entry(*d).or_default() += n;
            }
        }
        out
    }

    /// Поиск: -> (документ, оценка), лучшие сначала. Оценка — `-bm25()` FTS5 (больше — лучше);
    /// при равенстве — меньший id раньше.
    pub fn search(&self, terms: &[Term], mode: Mode) -> Vec<(i64, f64)> {
        if terms.is_empty() || self.docs.is_empty() {
            return vec![];
        }
        let n = self.docs.len() as f64;
        let avg = (self.total_len as f64 / n).max(1.0);
        let (k1, b) = (1.2, 0.75);
        let per: Vec<HashMap<i64, u32>> = terms.iter().map(|t| self.matches(t)).collect();
        let mut cand: HashMap<i64, usize> = HashMap::new();
        for m in &per {
            for d in m.keys() {
                *cand.entry(*d).or_default() += 1;
            }
        }
        let need = if mode == Mode::All { per.len() } else { 1 };
        let mut out: Vec<(i64, f64)> = cand
            .into_iter()
            .filter(|(_, c)| *c >= need)
            .map(|(d, _)| {
                let dl = *self.docs.get(&d).unwrap_or(&0) as f64;
                let mut s = 0.0;
                for m in &per {
                    let Some(&tf) = m.get(&d) else { continue };
                    let nq = m.len() as f64;
                    let idf = ((n - nq + 0.5) / (nq + 0.5)).ln().max(1e-6);
                    let tf = tf as f64;
                    s += idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg));
                }
                (d, s)
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_like_unicode61() {
        assert_eq!(
            tokenize("Café, naïve-RÉSUMÉ ёжик Йод x_y 42"),
            vec!["cafe", "naive", "resume", "ёжик", "йод", "x", "y", "42"]
        );
    }

    #[test]
    fn bm25_order_and_modes() {
        let mut ix = Index::new();
        ix.add(1, "ржавый хаб на расте");
        ix.add(2, "хаб хаб хаб");
        ix.add(3, "питон");
        let r = ix.search(&terms("хаб"), Mode::All);
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(ix.search(&terms("хаб питон"), Mode::All).len(), 0);
        assert_eq!(ix.search(&terms("хаб питон"), Mode::Any).len(), 3);
        assert_eq!(ix.search(&terms("рас*"), Mode::All)[0].0, 1);
        ix.remove(2);
        assert_eq!(ix.search(&terms("хаб"), Mode::All).len(), 1);
        ix.add(1, "другое");
        assert!(ix.search(&terms("хаб"), Mode::All).is_empty());
    }
}
