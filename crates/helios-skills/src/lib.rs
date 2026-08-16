//! helios-skills — SKILL.md-based procedural memory + self-improvement loop.
//!
//! # What is a Skill?
//!
//! A skill is a Markdown file (`SKILL.md` or `<name>.md`) that the agent
//! uses as procedural memory.  Skills are injected into the system prompt
//! so the agent "knows" how to do things — without burning context on every
//! turn.
//!
//! # Skill anatomy
//!
//! ```markdown
//! ---
//! name: github-pr
//! description: How to create and manage GitHub pull requests
//! version: 1
//! tags: [git, github, code-review]
//! category: devops
//! ---
//!
//! ## Steps
//! 1. Always create a branch before making changes.
//! 2. Write descriptive commit messages…
//! ```
//!
//! # Scan locations (in priority order)
//!
//! 1. `$HELIOS_HOME/skills/`    — user-owned, agent can create/patch here
//! 2. `<config.skills_dir>/`   — additional user-configured directory
//! 3. Bundled skills shipped with `helios-skills` (read-only)
//!
//! # Self-improvement loop
//!
//! After every completed turn the agent can write or patch SKILL.md files
//! via the `skill_write` tool (registered by this crate).  The `Curator`
//! enforces a lifecycle:
//!
//! ```text
//! active → (unused > 30 days) → stale → (unused > 90 days) → archived
//! ```
//!
//! Archived skills move to `$HELIOS_HOME/skills/.archive/` and are never
//! deleted — only hidden from the active skill listing.

pub mod skill;
pub mod loader;
pub mod curator;
pub mod tool;
pub mod review;

pub use skill::{Skill, SkillFrontMatter};
pub use loader::SkillLoader;
pub use curator::Curator;
pub use tool::{SkillWriteTool, write_skill_file};
pub use review::{BackgroundReviewer, build_transcript};
