use crate::{
    actions::{Reply, Request, checked, list},
    node::{Node, Peer},
};
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::Path};

// Snapshot the names before creating any destination. Even on loopback a
// destination inside the source must never feed new files into the traversal.
pub fn copy(node: &Node, peer: Peer, local: String, remote: String, upload: bool) -> Result<Reply> {
    ensure!(!local.is_empty() && !remote.is_empty(), "Нужны оба пути");
    let mut plan = vec![(local, remote, true, 0usize)];
    let mut index = 0;
    while index < plan.len() {
        let (here, there, dir, depth) = plan[index].clone();
        index += 1;
        if !dir {
            continue;
        }
        ensure!(depth < 64, "Глубина папок превышает 64");
        let parent = if upload { &here } else { &there };
        let rows = if upload {
            list(parent)?
        } else {
            node.call(peer, Request::List(parent.clone()), "")?
        };
        let Reply::Entries(rows) = rows else {
            bail!("Ожидался каталог")
        };
        for (child, folder) in rows {
            let path = Path::new(&child);
            let name = path.file_name().context("Некорректное имя файла")?;
            ensure!(
                path.parent() == Some(Path::new(parent)) && !name.to_string_lossy().contains(':'),
                "Недопустимый дочерний путь"
            );
            ensure!(plan.len() < 10000, "Лимит 10 000 записей");
            let join = |base: &str| Path::new(base).join(name).display().to_string();
            plan.push((join(&here), join(&there), folder, depth + 1));
        }
    }
    let mut count = 0;
    for (here, there, dir, _) in plan {
        let local = checked(&here)?;
        match (upload, dir) {
            (false, true) => fs::create_dir(&local)?,
            (true, true) => {
                node.call(peer, Request::MakeDir(there), "")?;
            }
            (false, false) => {
                node.call(peer, Request::Read(there), &here)?;
                count += 1;
            }
            (true, false) => {
                node.call(peer, Request::Write(there, local.metadata()?.len()), &here)?;
                count += 1;
            }
        }
    }
    Ok(Reply::Ok(format!("Скопировано файлов: {count}")))
}
