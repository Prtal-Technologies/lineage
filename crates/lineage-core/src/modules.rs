//! Optional feature modules and the capabilities they provide.
//!
//! Lineage's core (people, relationships, the `.lineage` format, GEDCOM,
//! layout) is always on. Everything on top of it that not every user
//! wants — today the Dynasty tools — is an opt-in **module**, described by
//! a [`ModuleDescriptor`] and registered in a [`ModuleRegistry`]. The app
//! keeps the user's choice as a [`ModuleSet`] and asks it which
//! [`Capability`]s are on before showing a module's UI or visuals.
//!
//! # Boundaries
//!
//! * **Versioned adapter boundary.** Every descriptor names the
//!   [`MODULE_API_VERSION`] it was written against. The registry refuses
//!   descriptors built for another version
//!   ([`ModuleError::IncompatibleApi`]) instead of loading them half-way.
//! * **Core data vs module metadata.** A module never owns stored data.
//!   Fields a module presents (for Dynasty: `house`, `title`, `is_ruler`)
//!   live in [`crate::model::PersonData`] and are read, written and
//!   preserved by the core file format whether or not the module is
//!   enabled; [`ModuleDescriptor::data_fields`] only documents which
//!   fields a module's UI edits. Which modules are enabled is an app
//!   preference, never part of a `.lineage` file, so toggling a module can
//!   not change or drop anything in a tree.
//! * **Graceful unknowns.** Stored preferences may name modules this build
//!   does not know (a newer or older version wrote them) or modules whose
//!   dependencies are unavailable. [`ModuleRegistry::resolve`] skips those
//!   and reports them in a [`Resolution`] rather than failing.
//!
//! # Determinism
//!
//! Descriptors are kept sorted by id; [`ModuleRegistry::initialization_order`]
//! is a topological order (dependencies first) with ties broken by id, so
//! the same set always initialises in the same order.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Version of the module boundary (descriptor shape and capability
/// semantics). Bump it when a change would make an older descriptor
/// misbehave; the registry then rejects descriptors of other versions.
pub const MODULE_API_VERSION: u32 = 1;

/// A named feature a module provides, e.g. `dynasty.card-visuals`. The app
/// checks capabilities, not module ids, before showing a feature, so a
/// capability can later move between modules without touching call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Capability(pub &'static str);

impl Capability {
    pub fn id(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// Describes one optional module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDescriptor {
    /// Stable id stored in preferences: lowercase ASCII letters, digits,
    /// `-`, `_` and `.`.
    pub id: &'static str,
    /// Human-readable name.
    pub name: &'static str,
    /// The module's own version, shown to users.
    pub version: &'static str,
    /// One or two sentences on what the module adds.
    pub description: &'static str,
    /// Ids of modules that must be enabled for this one to work.
    pub dependencies: &'static [&'static str],
    /// What the module provides while enabled.
    pub capabilities: &'static [Capability],
    /// Enabled on first run (when no preference is stored).
    pub default_enabled: bool,
    /// The [`MODULE_API_VERSION`] this descriptor was written against.
    pub api_version: u32,
    /// Core [`crate::model::PersonData`] fields the module's UI presents.
    /// Documentation only: the core always stores these fields.
    pub data_fields: &'static [&'static str],
}

/// Why a module could not be registered or enabled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModuleError {
    #[error("unknown module “{0}”")]
    Unknown(String),
    #[error("invalid module id “{0}”")]
    InvalidId(String),
    #[error("module “{0}” is registered twice")]
    Duplicate(String),
    #[error("module “{id}” needs module API {required}, this build provides {supported}")]
    IncompatibleApi {
        id: String,
        required: u32,
        supported: u32,
    },
    #[error("module “{id}” needs “{dependency}”, which is not available")]
    MissingDependency { id: String, dependency: String },
    #[error("module “{0}” depends on itself through its dependencies")]
    DependencyCycle(String),
}

/// The enabled modules. Built only through a [`ModuleRegistry`], so every
/// id in it is registered and its dependencies are enabled too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleSet {
    enabled: BTreeSet<&'static str>,
    capabilities: BTreeSet<Capability>,
}

impl ModuleSet {
    /// No modules enabled.
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.enabled.contains(id)
    }

    /// Whether an enabled module provides `cap`.
    pub fn has(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Enabled ids, sorted: the value to persist.
    pub fn ids(&self) -> Vec<&'static str> {
        self.enabled.iter().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.enabled.is_empty()
    }

    fn rebuild_capabilities(&mut self, registry: &ModuleRegistry) {
        self.capabilities = self
            .enabled
            .iter()
            .filter_map(|id| registry.get(id))
            .flat_map(|d| d.capabilities.iter().copied())
            .collect();
    }
}

/// The outcome of turning stored module ids into a [`ModuleSet`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolution {
    pub set: ModuleSet,
    /// Requested ids this build does not know, sorted and de-duplicated.
    pub unknown: Vec<String>,
    /// Requested known modules that could not be enabled, with the reason.
    pub rejected: Vec<(String, ModuleError)>,
}

/// All modules this build knows about.
#[derive(Debug, Clone, Default)]
pub struct ModuleRegistry {
    modules: BTreeMap<&'static str, ModuleDescriptor>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

impl ModuleRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// The registry of Lineage's built-in modules.
    pub fn builtin() -> Self {
        let mut r = Self::new();
        r.register(dynasty::descriptor())
            .expect("built-in modules are valid");
        r
    }

    /// Adds a module. Rejects invalid or duplicate ids and descriptors for
    /// another [`MODULE_API_VERSION`]. Dependencies are checked when the
    /// module is enabled, so modules may be registered in any order.
    pub fn register(&mut self, descriptor: ModuleDescriptor) -> Result<(), ModuleError> {
        let id = descriptor.id;
        if !valid_id(id) {
            return Err(ModuleError::InvalidId(id.to_owned()));
        }
        if descriptor.api_version != MODULE_API_VERSION {
            return Err(ModuleError::IncompatibleApi {
                id: id.to_owned(),
                required: descriptor.api_version,
                supported: MODULE_API_VERSION,
            });
        }
        if self.modules.contains_key(id) {
            return Err(ModuleError::Duplicate(id.to_owned()));
        }
        self.modules.insert(id, descriptor);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&ModuleDescriptor> {
        self.modules.get(id)
    }

    /// Every module, sorted by id.
    pub fn descriptors(&self) -> impl Iterator<Item = &ModuleDescriptor> {
        self.modules.values()
    }

    pub fn len(&self) -> usize {
        self.modules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// `id` and everything it transitively depends on, dependencies first
    /// (ties by id). Fails on an unknown module, a missing dependency or a
    /// cycle.
    pub fn dependency_closure(&self, id: &str) -> Result<Vec<&'static str>, ModuleError> {
        let mut order = Vec::new();
        let mut visiting = BTreeSet::new();
        self.visit(id, &mut visiting, &mut order)?;
        Ok(order)
    }

    fn visit(
        &self,
        id: &str,
        visiting: &mut BTreeSet<&'static str>,
        order: &mut Vec<&'static str>,
    ) -> Result<(), ModuleError> {
        let d = self
            .get(id)
            .ok_or_else(|| ModuleError::Unknown(id.to_owned()))?;
        if order.contains(&d.id) {
            return Ok(());
        }
        if !visiting.insert(d.id) {
            return Err(ModuleError::DependencyCycle(d.id.to_owned()));
        }
        let mut deps: Vec<&str> = d.dependencies.to_vec();
        deps.sort_unstable();
        for dep in deps {
            self.visit(dep, visiting, order).map_err(|e| match e {
                ModuleError::Unknown(missing) => ModuleError::MissingDependency {
                    id: d.id.to_owned(),
                    dependency: missing,
                },
                other => other,
            })?;
        }
        visiting.remove(d.id);
        order.push(d.id);
        Ok(())
    }

    /// Modules that (transitively) depend on `id`, sorted.
    pub fn dependents(&self, id: &str) -> Vec<&'static str> {
        let mut out = BTreeSet::new();
        let mut frontier = vec![id];
        while let Some(cur) = frontier.pop() {
            for d in self.modules.values() {
                if d.dependencies.contains(&cur) && out.insert(d.id) {
                    frontier.push(d.id);
                }
            }
        }
        out.remove(id);
        out.into_iter().collect()
    }

    /// The modules enabled on first run.
    pub fn defaults(&self) -> Resolution {
        self.resolve(
            self.modules
                .values()
                .filter(|d| d.default_enabled)
                .map(|d| d.id),
        )
    }

    /// Enables the requested ids (and their dependencies). Unknown ids and
    /// modules that cannot be enabled are skipped and reported; this never
    /// fails, so stale or foreign preferences can not break start-up.
    pub fn resolve<'a>(&self, requested: impl IntoIterator<Item = &'a str>) -> Resolution {
        let requested: BTreeSet<&str> = requested.into_iter().map(str::trim).collect();
        let mut res = Resolution::default();
        for id in requested {
            if id.is_empty() {
                continue;
            }
            if self.get(id).is_none() {
                res.unknown.push(id.to_owned());
                continue;
            }
            match self.dependency_closure(id) {
                Ok(ids) => res.set.enabled.extend(ids),
                Err(e) => res.rejected.push((id.to_owned(), e)),
            }
        }
        res.set.rebuild_capabilities(self);
        res
    }

    /// Enables `id` and its dependencies in `set`. Returns the ids that
    /// were newly enabled, dependencies first. `set` is unchanged on error.
    pub fn enable(&self, set: &mut ModuleSet, id: &str) -> Result<Vec<&'static str>, ModuleError> {
        let closure = self.dependency_closure(id)?;
        let added: Vec<&'static str> = closure
            .into_iter()
            .filter(|m| set.enabled.insert(m))
            .collect();
        set.rebuild_capabilities(self);
        Ok(added)
    }

    /// Disables `id` and every enabled module that depends on it, so no
    /// enabled module is left without its dependencies. Returns the ids
    /// that were disabled, sorted (empty if `id` was not enabled).
    pub fn disable(&self, set: &mut ModuleSet, id: &str) -> Vec<&'static str> {
        let mut removed: Vec<&'static str> = std::iter::once(id)
            .chain(self.dependents(id))
            .filter_map(|m| set.enabled.take(m))
            .collect();
        removed.sort_unstable();
        set.rebuild_capabilities(self);
        removed
    }

    /// The enabled modules in initialisation order: dependencies before
    /// dependents, otherwise by id.
    pub fn initialization_order(&self, set: &ModuleSet) -> Vec<&ModuleDescriptor> {
        // Kahn's algorithm: repeatedly take the smallest id whose enabled
        // dependencies are all initialised. A `ModuleSet` is always
        // dependency-consistent and acyclic, so every module is emitted.
        let nodes: Vec<&ModuleDescriptor> =
            set.enabled.iter().filter_map(|id| self.get(id)).collect();
        let mut pending: BTreeMap<&'static str, usize> = nodes
            .iter()
            .map(|d| {
                // Distinct ids: a dependency listed twice is still one
                // edge, released once when it is emitted below.
                let deps = d
                    .dependencies
                    .iter()
                    .filter(|dep| set.enabled.contains(*dep))
                    .collect::<BTreeSet<_>>()
                    .len();
                (d.id, deps)
            })
            .collect();
        let mut ready: BTreeSet<&'static str> = pending
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut order = Vec::with_capacity(nodes.len());
        while let Some(id) = ready.pop_first() {
            pending.remove(id);
            order.push(id);
            for d in &nodes {
                if d.dependencies.contains(&id) {
                    if let Some(n) = pending.get_mut(d.id) {
                        *n -= 1;
                        if *n == 0 {
                            ready.insert(d.id);
                        }
                    }
                }
            }
        }
        order.into_iter().filter_map(|id| self.get(id)).collect()
    }
}

/// The Dynasty module: houses, titles, rulers and the succession line.
pub mod dynasty {
    use super::{Capability, ModuleDescriptor, MODULE_API_VERSION};

    /// Module id, as stored in preferences.
    pub const ID: &str = "dynasty";
    /// Explore → Dynasty ribbon group (Succession, House Filter).
    pub const RIBBON: Capability = Capability("dynasty.ribbon");
    /// The Inspector's "Dynasty & Title" section.
    pub const INSPECTOR: Capability = Capability("dynasty.inspector");
    /// House accent bars, ruler crowns and title · house subtitles on
    /// cards, on the canvas and in image exports.
    pub const CARD_VISUALS: Capability = Capability("dynasty.card-visuals");
    /// The Succession highlight of rulers and the links between them.
    pub const SUCCESSION: Capability = Capability("dynasty.succession");
    /// Showing only one house on the canvas.
    pub const HOUSE_FILTER: Capability = Capability("dynasty.house-filter");

    pub fn descriptor() -> ModuleDescriptor {
        ModuleDescriptor {
            id: ID,
            name: "Dynasty",
            version: "1.0.0",
            description: "Houses, titles and rulers: house colour bars, ruler crowns and \
                          title lines on cards, the Succession highlight and the House \
                          Filter.",
            dependencies: &[],
            capabilities: &[RIBBON, INSPECTOR, CARD_VISUALS, SUCCESSION, HOUSE_FILTER],
            default_enabled: false,
            api_version: MODULE_API_VERSION,
            data_fields: &["house", "title", "is_ruler"],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(id: &'static str, deps: &'static [&'static str]) -> ModuleDescriptor {
        ModuleDescriptor {
            id,
            name: id,
            version: "0.1.0",
            description: "",
            dependencies: deps,
            capabilities: &[],
            default_enabled: false,
            api_version: MODULE_API_VERSION,
            data_fields: &[],
        }
    }

    const A_CAP: Capability = Capability("a.cap");
    const C_CAP: Capability = Capability("c.cap");

    /// a <- b <- c, plus an independent d. Registered out of order.
    fn chain() -> ModuleRegistry {
        let mut r = ModuleRegistry::new();
        r.register(ModuleDescriptor {
            capabilities: &[C_CAP],
            ..module("c", &["b"])
        })
        .unwrap();
        r.register(module("d", &[])).unwrap();
        r.register(ModuleDescriptor {
            capabilities: &[A_CAP],
            ..module("a", &[])
        })
        .unwrap();
        r.register(module("b", &["a"])).unwrap();
        r
    }

    #[test]
    fn builtin_has_dynasty_disabled_by_default() {
        let r = ModuleRegistry::builtin();
        let d = r.get(dynasty::ID).expect("dynasty registered");
        assert!(!d.default_enabled);
        assert_eq!(d.data_fields, ["house", "title", "is_ruler"]);
        assert!(d.capabilities.contains(&dynasty::CARD_VISUALS));
        let defaults = r.defaults();
        assert!(defaults.set.is_empty());
        assert!(!defaults.set.has(dynasty::RIBBON));
        assert!(defaults.unknown.is_empty() && defaults.rejected.is_empty());
    }

    #[test]
    fn descriptors_are_sorted_by_id() {
        let ids: Vec<_> = chain().descriptors().map(|d| d.id).collect();
        assert_eq!(ids, ["a", "b", "c", "d"]);
    }

    #[test]
    fn register_rejects_bad_duplicate_and_incompatible_modules() {
        let mut r = chain();
        assert_eq!(
            r.register(module("a", &[])),
            Err(ModuleError::Duplicate("a".into()))
        );
        for bad in ["", "Has Caps", "sp ace", "ünï"] {
            assert_eq!(
                r.register(module(bad, &[])),
                Err(ModuleError::InvalidId(bad.into()))
            );
        }
        let future = ModuleDescriptor {
            api_version: MODULE_API_VERSION + 1,
            ..module("future", &[])
        };
        assert_eq!(
            r.register(future),
            Err(ModuleError::IncompatibleApi {
                id: "future".into(),
                required: MODULE_API_VERSION + 1,
                supported: MODULE_API_VERSION,
            })
        );
        assert!(r.get("future").is_none());
        assert_eq!(r.len(), 4);
    }

    #[test]
    fn enabling_enables_dependencies_first() {
        let r = chain();
        let mut set = ModuleSet::empty();
        assert_eq!(r.enable(&mut set, "c").unwrap(), ["a", "b", "c"]);
        assert_eq!(set.ids(), ["a", "b", "c"]);
        assert!(set.has(A_CAP) && set.has(C_CAP));
        // Enabling again adds nothing.
        assert!(r.enable(&mut set, "b").unwrap().is_empty());
        assert_eq!(r.enable(&mut set, "d").unwrap(), ["d"]);
    }

    #[test]
    fn disabling_cascades_to_dependents_only() {
        let r = chain();
        let mut set = r.resolve(["c", "d"]).set;
        assert_eq!(r.disable(&mut set, "b"), ["b", "c"]);
        assert_eq!(set.ids(), ["a", "d"]);
        assert!(set.has(A_CAP) && !set.has(C_CAP));
        assert!(r.disable(&mut set, "b").is_empty(), "already off");
        assert!(r.disable(&mut set, "nope").is_empty(), "unknown is a no-op");
        assert_eq!(r.dependents("a"), ["b", "c"]);
        assert!(r.dependents("d").is_empty());
    }

    #[test]
    fn unknown_ids_are_reported_not_fatal() {
        let r = chain();
        let mut set = ModuleSet::empty();
        assert_eq!(
            r.enable(&mut set, "ghost"),
            Err(ModuleError::Unknown("ghost".into()))
        );
        assert!(set.is_empty());
        let res = r.resolve(["zeta", "a", " ", "ghost", "zeta", " d "]);
        assert_eq!(res.set.ids(), ["a", "d"]);
        assert_eq!(res.unknown, ["ghost", "zeta"]);
        assert!(res.rejected.is_empty());
    }

    #[test]
    fn missing_dependencies_and_cycles_are_rejected_cleanly() {
        let mut r = ModuleRegistry::new();
        r.register(module("orphan", &["absent"])).unwrap();
        r.register(module("x", &["y"])).unwrap();
        r.register(module("y", &["x"])).unwrap();
        r.register(module("ok", &[])).unwrap();
        let mut set = ModuleSet::empty();
        assert_eq!(
            r.enable(&mut set, "orphan"),
            Err(ModuleError::MissingDependency {
                id: "orphan".into(),
                dependency: "absent".into()
            })
        );
        assert!(matches!(
            r.enable(&mut set, "x"),
            Err(ModuleError::DependencyCycle(_))
        ));
        assert!(set.is_empty(), "failed enables change nothing");
        let res = r.resolve(["orphan", "x", "ok"]);
        assert_eq!(res.set.ids(), ["ok"]);
        let rejected: Vec<_> = res.rejected.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(rejected, ["orphan", "x"]);
    }

    #[test]
    fn initialization_order_is_deterministic_and_dependency_first() {
        let r = chain();
        let set = r.resolve(["d", "c"]).set;
        let order: Vec<_> = r.initialization_order(&set).iter().map(|d| d.id).collect();
        assert_eq!(order, ["a", "b", "c", "d"]);
        let again = r.resolve(["c", "d"]).set;
        assert_eq!(set, again);
    }

    #[test]
    fn initialization_order_breaks_ties_by_id_among_ready_modules() {
        // a depends on z; b is independent. b and z are ready first, so id
        // order gives b, z, then a (not depth-first z, a, b).
        let mut r = ModuleRegistry::new();
        r.register(module("a", &["z"])).unwrap();
        r.register(module("b", &[])).unwrap();
        r.register(module("z", &[])).unwrap();
        let set = r.resolve(["a", "b", "z"]).set;
        let order: Vec<_> = r.initialization_order(&set).iter().map(|d| d.id).collect();
        assert_eq!(order, ["b", "z", "a"]);
        // Diamond: m needs k and l, both need j; x is independent.
        let mut r = ModuleRegistry::new();
        r.register(module("m", &["l", "k"])).unwrap();
        r.register(module("l", &["j"])).unwrap();
        r.register(module("k", &["j"])).unwrap();
        r.register(module("j", &[])).unwrap();
        r.register(module("x", &[])).unwrap();
        let set = r.resolve(["m", "x"]).set;
        let order: Vec<_> = r.initialization_order(&set).iter().map(|d| d.id).collect();
        assert_eq!(order, ["j", "k", "l", "m", "x"]);
    }

    #[test]
    fn duplicate_dependency_ids_count_once() {
        let mut r = ModuleRegistry::new();
        r.register(module("a", &["z", "z"])).unwrap();
        r.register(module("b", &["a", "z", "a"])).unwrap();
        r.register(module("z", &[])).unwrap();
        let set = r.resolve(["b"]).set;
        assert_eq!(set.ids(), ["a", "b", "z"]);
        let order: Vec<_> = r.initialization_order(&set).iter().map(|d| d.id).collect();
        assert_eq!(order, ["z", "a", "b"], "no module silently omitted");
        assert_eq!(r.dependency_closure("b").unwrap(), ["z", "a", "b"]);
        assert_eq!(r.dependents("z"), ["a", "b"]);
        let mut set = set;
        assert_eq!(r.disable(&mut set, "z"), ["a", "b", "z"]);
        assert!(set.is_empty());
    }

    #[test]
    fn errors_read_well() {
        assert_eq!(
            ModuleError::Unknown("x".into()).to_string(),
            "unknown module “x”"
        );
        assert_eq!(dynasty::CARD_VISUALS.to_string(), "dynasty.card-visuals");
    }
}
