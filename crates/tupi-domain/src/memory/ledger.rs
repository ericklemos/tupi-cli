//! Snapshot estrito e publicação do ledger de fatos.

use super::{FACTS_FILE, Fact, parse_fact};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

fn regular(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta)),
        Ok(_) => Err(io::Error::new(ErrorKind::InvalidInput, "ledger: esperado arquivo regular")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn checked_path(root: &Path) -> io::Result<PathBuf> {
    let mut path = root.canonicalize()?;
    for part in [".agents", "tupi"] {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(io::Error::new(ErrorKind::InvalidInput, "ledger: esperado diretório real sob o root")),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    path.push(FACTS_FILE);
    regular(&path)?;
    Ok(path)
}

/// Lock estável entre processos: nunca travar o inode que o rename substitui.
/// O arquivo de lock não é removido (inclusive quando não há mais escritores).
pub(super) fn lock(root: &Path) -> io::Result<File> {
    let path = checked_path(root)?;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let path = checked_path(root)?.with_file_name("facts.lock");
    regular(&path)?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    file.lock()?;
    Ok(file)
}

#[derive(Debug)]
pub struct FactsSnapshot {
    path: PathBuf,
    revision: Option<blake3::Hash>,
    active: Vec<Fact>,
    forgotten: BTreeMap<String, String>,
}

impl FactsSnapshot {
    pub fn exists(&self) -> bool {
        self.revision.is_some()
    }

    pub fn active(&self) -> &[Fact] {
        &self.active
    }
}

/// Leitura sem limite de listagem. Uma leitura durante um append parcial pode
/// falhar; em vez de tentar corrigir o log, o chamador abandona a consolidação.
pub fn snapshot_facts(root: &Path) -> io::Result<FactsSnapshot> {
    let path = checked_path(root)?;
    let mut snapshot = FactsSnapshot {
        path,
        revision: None,
        active: Vec::new(),
        forgotten: BTreeMap::new(),
    };
    let Some(bytes) = read(&snapshot.path)? else {
        return Ok(snapshot);
    };
    snapshot.revision = Some(blake3::hash(&bytes));
    let body = std::str::from_utf8(&bytes).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let mut latest = BTreeMap::new();
    for (position, line) in body.split_terminator('\n').enumerate() {
        let fact = parse_fact(line).ok_or_else(|| {
            io::Error::new(ErrorKind::InvalidData, format!("ledger: registro inválido na linha {}", position + 1))
        })?;
        latest.insert(fact.id.clone(), (fact, line));
    }
    for (id, (fact, line)) in latest {
        if fact.live() {
            snapshot.active.push(fact);
        } else {
            snapshot.forgotten.insert(id, line.to_owned());
        }
    }
    Ok(snapshot)
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    if regular(path)?.is_none() {
        return Ok(None);
    }
    fs::read(path).map(Some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishFacts {
    Applied,
    Unchanged,
    Conflict,
    Cancelled,
}

/// Valida, prepara o temporário no mesmo diretório e troca o ledger sob a
/// mesma exclusão de `record`/`forget`. `cancelled` é checado junto da troca.
pub fn publish_facts(
    root: &Path,
    snapshot: &FactsSnapshot,
    proposed: &[Fact],
    cancelled: impl Fn() -> bool,
) -> io::Result<PublishFacts> {
    let path = checked_path(root)?;
    if path != snapshot.path {
        return Err(io::Error::new(ErrorKind::InvalidInput, "ledger: snapshot de outro caminho"));
    }
    let mut proposed: Vec<_> = proposed.iter().collect();
    proposed.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    let mut seen = HashSet::new();
    for fact in &proposed {
        if !fact.live() || fact.id.is_empty() || fact.text.trim().is_empty()
            || !seen.insert(&fact.id) || snapshot.forgotten.contains_key(&fact.id)
        {
            return Err(io::Error::new(ErrorKind::InvalidInput, "ledger: substituição contém registro inválido, repetido ou esquecido"));
        }
    }
    if cancelled() {
        return Ok(PublishFacts::Cancelled);
    }
    // Não crie diretório/lock nem arquivo para um acervo ausente.
    if snapshot.revision.is_none() {
        return Ok(if proposed.is_empty() && read(&path)?.is_none() {
            PublishFacts::Unchanged
        } else {
            PublishFacts::Conflict
        });
    }
    let _lock = lock(root)?;
    let current = read(&checked_path(root)?)?;
    if current.as_deref().map(blake3::hash) != snapshot.revision {
        return Ok(PublishFacts::Conflict);
    }
    if proposed.iter().copied().eq(snapshot.active.iter()) {
        return Ok(PublishFacts::Unchanged);
    }
    replace(&path, snapshot, &proposed, cancelled)
}

fn replace(
    path: &Path,
    snapshot: &FactsSnapshot,
    proposed: &[&Fact],
    cancelled: impl Fn() -> bool,
) -> io::Result<PublishFacts> {
    let mut file = tempfile::Builder::new()
        .prefix(".facts-")
        .tempfile_in(path.parent().unwrap())?;
    for fact in proposed {
        serde_json::to_writer(&mut file, fact)?;
        file.write_all(b"\n")?;
    }
    for line in snapshot.forgotten.values() {
        writeln!(file, "{line}")?;
    }
    file.as_file().sync_all()?;
    if cancelled() {
        return Ok(PublishFacts::Cancelled);
    }
    file.persist(path).map_err(|error| error.error)?;
    Ok(PublishFacts::Applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{facts_path, forget, record};

    #[test]
    fn strict_snapshot_covers_the_whole_log() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(!snapshot_facts(root).unwrap().exists());
        fs::create_dir_all(facts_path(root).parent().unwrap()).unwrap();
        fs::write(facts_path(root), "").unwrap();
        let empty = snapshot_facts(root).unwrap();
        assert!(empty.exists() && empty.active().is_empty());
        for index in 0..25 {
            let fact = record(root, &format!("fato {index}"), vec![], "test").unwrap().unwrap();
            if index == 0 {
                forget(root, &fact.id).unwrap();
            }
        }
        let snapshot = snapshot_facts(root).unwrap();
        assert_eq!(snapshot.active().len(), 24);
        assert_eq!(snapshot.forgotten.len(), 1);
    }
}
