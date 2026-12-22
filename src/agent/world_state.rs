//! Versioned context sections.
//!
//! Repository context — `AGENTS.md`, skills, `ARCHITECTURE.md`, and the
//! working directory — changes rarely but is re-sent often. Sending it inside
//! the system prompt means every request repeats it whether or not it changed,
//! and a change silently invalidates the cached prefix.
//!
//! A section is addressed by a stable `id` and fingerprinted by content. The
//! session stores the fingerprint of what the model has already been given. Each
//! turn the harness diffs the current sections against that snapshot and emits:
//!
//! - the full section, when the model has never seen it;
//! - a replacement notice plus the new body, when it changed;
//! - a removal notice, when it no longer applies;
//! - nothing at all, when it is unchanged.
//!
//! After compaction, only sections still present in the retained history stay in
//! the snapshot. The rest are re-emitted, so the model never has to guess which
//! context survived.

use std::collections::BTreeMap;

/// One piece of repository context, addressed by a stable id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub id: &'static str,
    pub body: String,
}

impl Section {
    pub fn new(id: &'static str, body: impl Into<String>) -> Self {
        Self {
            id,
            body: body.into(),
        }
    }

    /// Marker that opens this section in model-visible text.
    pub fn open_marker(&self) -> String {
        format!("<{}>", self.id)
    }

    /// Fingerprint of the body. FNV-1a keeps this dependency-free and stable
    /// across runs; it is a change detector, not a security primitive.
    pub fn hash(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in self.body.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    /// Full render, used the first time the model sees this section.
    pub fn render_full(&self) -> String {
        format!("<{}>\n{}\n</{}>", self.id, self.body, self.id)
    }

    /// Render that replaces an earlier version in the transcript.
    pub fn render_replacement(&self) -> String {
        format!(
            "This replaces the previously provided <{id}> section.\n<{id}>\n{body}\n</{id}>",
            id = self.id,
            body = self.body
        )
    }
}

/// Render that retires a section the model was previously given.
pub fn render_removal(id: &str) -> String {
    format!("The previously provided <{id}> section no longer applies.")
}

/// Section messages are model input, not visible compaction summaries.
pub fn is_section(text: &str) -> bool {
    text.starts_with("This replaces the previously provided <")
        || text.starts_with("The previously provided <")
        || text
            .strip_prefix('<')
            .and_then(|s| s.split_once(">\n"))
            .is_some_and(|(id, body)| body.ends_with(&format!("\n</{id}>")))
}

/// What the model has already been given: section id to content fingerprint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    hashes: BTreeMap<String, u64>,
}

impl Snapshot {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_map(hashes: BTreeMap<String, u64>) -> Self {
        Self { hashes }
    }

    pub fn into_map(self) -> BTreeMap<String, u64> {
        self.hashes
    }

    pub fn get(&self, id: &str) -> Option<u64> {
        self.hashes.get(id).copied()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }
}

/// Result of comparing current sections with the previous snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// Sections to append to the transcript, in id order.
    pub messages: Vec<String>,
    /// Snapshot that accounts for those messages.
    pub snapshot: Snapshot,
}

/// Compare `sections` with what the model has already been given.
pub fn diff(sections: &[Section], previous: &Snapshot) -> Diff {
    let mut ordered: Vec<&Section> = sections.iter().collect();
    ordered.sort_by_key(|section| section.id);

    let mut messages = Vec::new();
    let mut hashes = BTreeMap::new();
    for section in &ordered {
        let hash = section.hash();
        let unchanged = previous.get(section.id) == Some(hash);
        if !unchanged {
            let known = previous.get(section.id).is_some();
            messages.push(if known {
                section.render_replacement()
            } else {
                section.render_full()
            });
        }
        hashes.insert(section.id.to_string(), hash);
    }

    // Sections that were present before and are gone now get a removal notice.
    for id in previous.hashes.keys() {
        if !hashes.contains_key(id) {
            messages.push(render_removal(id));
        }
    }

    Diff {
        messages,
        snapshot: Snapshot::from_map(hashes),
    }
}

/// Narrow a snapshot to the sections still present in retained history.
///
/// Compaction drops older messages. A section whose marker survived compaction
/// is still in front of the model and does not need re-sending; one whose marker
/// was dropped must be treated as unknown so the next turn re-emits it.
pub fn retained_snapshot(previous: &Snapshot, retained: &str) -> Snapshot {
    let mut hashes = BTreeMap::new();
    for (id, hash) in previous.hashes.iter() {
        if retained.contains(&format!("<{id}>")) {
            hashes.insert(id.clone(), *hash);
        }
    }
    Snapshot::from_map(hashes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections() -> Vec<Section> {
        vec![
            Section::new("agents_md", "Run the tests before reporting."),
            Section::new("skills", "Skill: release checklist."),
        ]
    }

    #[test]
    fn first_diff_emits_every_section() {
        let diff = diff(&sections(), &Snapshot::empty());
        assert_eq!(diff.messages.len(), 2);
        assert!(diff.messages[0].starts_with("<agents_md>"));
        assert!(diff.messages[1].starts_with("<skills>"));
        assert_eq!(diff.snapshot.len(), 2);
    }

    #[test]
    fn unchanged_sections_emit_nothing() {
        let first = diff(&sections(), &Snapshot::empty());
        let second = diff(&sections(), &first.snapshot);
        assert!(second.messages.is_empty(), "{:?}", second.messages);
    }

    #[test]
    fn changed_section_emits_a_replacement_notice() {
        let first = diff(&sections(), &Snapshot::empty());
        let mut updated = sections();
        updated[0].body = "Run the tests AND the linter.".to_string();
        let second = diff(&updated, &first.snapshot);
        assert_eq!(second.messages.len(), 1);
        assert!(second.messages[0].contains("replaces the previously provided"));
        assert!(second.messages[0].contains("AND the linter"));
    }

    #[test]
    fn dropped_section_emits_a_removal_notice() {
        let first = diff(&sections(), &Snapshot::empty());
        let only_agents = vec![sections().remove(0)];
        let second = diff(&only_agents, &first.snapshot);
        assert_eq!(second.messages.len(), 1);
        assert_eq!(
            second.messages[0],
            "The previously provided <skills> section no longer applies."
        );
        assert_eq!(second.snapshot.len(), 1);
    }

    #[test]
    fn retained_marker_keeps_the_snapshot_entry() {
        let all = sections();
        let first = diff(&all, &Snapshot::empty());
        let retained = format!("{}", all[0].render_full());
        let narrowed = retained_snapshot(&first.snapshot, &retained);
        assert!(narrowed.get("agents_md").is_some());
        // Skills did not survive compaction, so it must be re-sent next turn.
        assert!(narrowed.get("skills").is_none());
        let next = diff(&all, &narrowed);
        assert_eq!(next.messages.len(), 1);
        assert!(next.messages[0].starts_with("<skills>"));
    }

    #[test]
    fn empty_retained_history_forgets_everything() {
        let all = sections();
        let first = diff(&all, &Snapshot::empty());
        let narrowed = retained_snapshot(&first.snapshot, "");
        assert!(narrowed.is_empty());
        assert_eq!(diff(&all, &narrowed).messages.len(), 2);
    }

    #[test]
    fn hashes_are_stable_and_content_sensitive() {
        let a = Section::new("x", "alpha");
        let b = Section::new("x", "alpha");
        let c = Section::new("x", "beta");
        assert_eq!(a.hash(), b.hash());
        assert_ne!(a.hash(), c.hash());
    }
}
