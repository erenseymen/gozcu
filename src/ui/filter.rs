//! What is typed into the search of the list: `system-monitor|gozcu`, `python & eren`, `:8080`.
use crate::collect::proc::Proc;
use std::collections::HashSet;

enum Term {
    Text(String),
    /// Matches nothing until `look_up` told who listens on the port.
    Port(u16, HashSet<u32>),
}

/// One of the alternatives must match with all of its terms; "&" and blanks both mean "and".
#[derive(Default)]
pub struct Filter(Vec<Vec<Term>>);

impl Filter {
    pub fn parse(q: &str) -> Self {
        let term = |w: &str| match w.strip_prefix(':') {
            // Just begun typing a port.
            Some("") => None,
            Some(p) if p.parse::<u16>().is_ok() => Some(Term::Port(p.parse().ok()?, HashSet::new())),
            _ => Some(Term::Text(w.to_lowercase())),
        };
        let words = |s: &str| -> Vec<Term> {
            s.split(|c: char| c == '&' || c.is_whitespace()).filter(|w| !w.is_empty()).filter_map(term).collect()
        };
        // Without empty alternatives, or "firefox|" would show everything while the rest is being typed.
        Filter(q.split('|').map(words).filter(|a| !a.is_empty()).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has_ports(&self) -> bool {
        self.0.iter().flatten().any(|t| matches!(t, Term::Port(..)))
    }

    pub fn look_up(&mut self, listeners: impl Fn(u16) -> Vec<u32>) {
        for t in self.0.iter_mut().flatten() {
            if let Term::Port(port, pids) = t {
                *pids = listeners(*port).into_iter().collect();
            }
        }
    }

    fn any(&self, hit: impl Fn(&Term) -> bool) -> bool {
        self.is_empty() || self.0.iter().any(|all| all.iter().all(&hit))
    }

    /// Whether the name of a group is enough, so that all of its processes belong to the result.
    pub fn matches_name(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.any(|t| matches!(t, Term::Text(w) if name.contains(w)))
    }

    /// Each term may match in any field. `group` is the name of the group being listed.
    pub fn matches(&self, p: &Proc, group: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        let [group, name, cmd, user] = [group, &p.name, &p.cmd, &p.user].map(|s| s.to_lowercase());
        let pid = p.pid.to_string();
        self.any(|t| match t {
            Term::Text(w) => group.contains(w) || name.contains(w) || cmd.contains(w) || user == *w || pid == *w,
            Term::Port(_, pids) => pids.contains(&p.pid),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(q: &str, group: &str) -> bool {
        let p = Proc {
            pid: 42,
            ppid: 1,
            start: 1,
            name: "tv-remote".into(),
            cmd: "/usr/bin/python /app/bin/tv-remote".into(),
            exe: "".into(),
            cgroup: "".into(),
            user: "eren".into(),
            state: 'S',
            nice: 0,
            threads: 1,
            cpu: 0.0,
            mem: 0,
            swap: 0,
            read: None,
            write: None,
            gpu: 0.0,
            vram: 0,
            gpus: vec![],
            kernel: false,
        };
        let mut f = Filter::parse(q);
        f.look_up(|port| if port == 8080 { vec![42] } else { vec![] });
        f.matches(&p, group)
    }

    #[test]
    fn every_word_must_match() {
        for q in ["", "tv remote", "remote  tv", "tv-remote", "python eren 42", "tv&remote", "TV & eren", "tv && 42"] {
            assert!(hits(q, ""), "{q}");
        }
        for q in ["tv firefox", "tv 4", "tv & firefox"] {
            assert!(!hits(q, ""), "{q}");
        }
        assert!(hits("room python", "Living Room"));
    }

    #[test]
    fn one_alternative_is_enough() {
        for q in ["firefox|tv", "tv | firefox", "firefox & x | tv & eren", "tv|", "| tv", "a || tv", "|", ":"] {
            assert!(hits(q, ""), "{q}");
        }
        // "&" binds tighter than "|".
        for q in ["firefox|code", "firefox|", "firefox | tv & code"] {
            assert!(!hits(q, ""), "{q}");
        }
    }

    #[test]
    fn ports_combine_with_words() {
        for q in [":8080", ":8080 tv", ":99 | tv", "firefox|:8080"] {
            assert!(hits(q, ""), "{q}");
        }
        for q in [":99", ":8080 & firefox", ":99999"] {
            assert!(!hits(q, ""), "{q}");
        }
        assert!(!Filter::parse(":8080").matches_name("8080"));
        assert!(Filter::parse("room | :8080").matches_name("Living Room"));
    }
}
