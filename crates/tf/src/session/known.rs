//! Every session tf knows, of every project, with the claude conversation ids it has had. Read from
//! the projects' folders; used to name the session that filed a card.

use super::*;
use crate::ops::KnownSession;
use std::time::SystemTime;

const FILES: [&str; 3] = ["sessions.json", "main-session", "main-session-ids"];

/// `projects` is (name, project folder).
pub fn known_in(projects: &[(String, PathBuf)]) -> Vec<KnownSession> {
    let mut out = vec![];
    for (project, dir) in projects {
        let mut add = |name: &str, id: &str| {
            if !id.is_empty() {
                out.push(KnownSession { project: project.clone(), name: name.to_string(), id: id.to_string() });
            }
        };
        let idf = dir.join("main-session");
        for id in read_history(&history_file(&idf)) {
            add(MAIN, &id);
        }
        add(MAIN, fs::read_to_string(&idf).unwrap_or_default().trim());
        for e in extras_in(dir).unwrap_or_default() {
            for id in e.ids.iter().chain([&e.id]) {
                add(&e.name, id);
            }
        }
    }
    out
}

/// `known_in` over all projects, archived too.
pub fn known_sessions() -> Vec<KnownSession> {
    let all = tf_core::store::list_all_projects().unwrap_or_default();
    known_in(&all.into_iter().map(|p| (p.name, p.dir)).collect::<Vec<_>>())
}

type Stamp = (PathBuf, Option<(SystemTime, u64)>);

/// `known_in` that reads the files again only when one of them changed.
#[derive(Default)]
pub struct KnownCache {
    stamps: Vec<Stamp>,
    list: Vec<KnownSession>,
}

impl KnownCache {
    pub fn get(&mut self, projects: &[(String, PathBuf)]) -> &[KnownSession] {
        let stamps: Vec<Stamp> = projects
            .iter()
            .flat_map(|(_, dir)| FILES.iter().map(move |f| dir.join(f)))
            .map(|p| {
                let m = fs::metadata(&p).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
                (p, m)
            })
            .collect();
        if stamps != self.stamps {
            self.list = known_in(projects);
            self.stamps = stamps;
        }
        &self.list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_all_ids_and_rereads_on_change() {
        let dir = std::env::temp_dir().join(format!("tf-known-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("main-session"), "m2\n").unwrap();
        fs::write(dir.join("main-session-ids"), "m1\n").unwrap();
        let projects = [("shop".to_string(), dir.clone())];
        let mut cache = KnownCache::default();
        let ids = |l: &[KnownSession]| l.iter().map(|k| format!("{}/{} {}", k.project, k.name, k.id)).collect::<Vec<_>>();
        assert_eq!(ids(cache.get(&projects)), ["shop/main m1", "shop/main m2"]);
        fs::write(dir.join("sessions.json"), r#"[{"name":"ideas","id":"b2","ids":["b1"]}]"#).unwrap();
        assert_eq!(ids(cache.get(&projects))[2..], ["shop/ideas b1", "shop/ideas b2"]);
        let _ = fs::remove_dir_all(dir);
    }
}
