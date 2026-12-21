use crate::{
    cargo_metadata::Dependency,
    types::{Feature, FeatureList},
};
use itertools::Itertools;
use std::collections::{BTreeSet, HashMap, HashSet};

pub fn fetch_feature_sets(package: &crate::cargo_metadata::Package) -> Vec<FeatureList> {
    let mut features = FeatureList::default();

    let mut denylist_and_alwayses = package.denylist.clone();
    denylist_and_alwayses.extend(package.always_include_features.iter().cloned());

    let filter_denylist_and_alwayses = |f: &Feature| !denylist_and_alwayses.contains(f);

    let mut implicit_features = HashSet::<&str>::new();
    let mut optional_dep_used_with_dep_syntax_outside_of_implicit_feature = HashSet::new();

    for (feature, implied_features) in &package.feature_map {
        for implied_dep in implied_features
            .iter()
            .filter_map(|v| v.strip_prefix("dep:"))
        {
            if implied_features.len() == 1 && implied_dep == feature {
                // Feature of the shape foo = ["dep:foo"]
                implicit_features.insert(feature);
            } else {
                optional_dep_used_with_dep_syntax_outside_of_implicit_feature.insert(implied_dep);
            }
        }
    }

    // If the dep is used with `dep:` syntax in another feature,
    // it's an explicit feature, because cargo wouldn't generate
    // the implicit feature.
    for x in &optional_dep_used_with_dep_syntax_outside_of_implicit_feature {
        implicit_features.remove(x);
    }

    if package.allowlist.is_empty() {
        if !package.skip_optional_dependencies {
            features.extend(
                fetch_optional_dependencies(package)
                    .filter(filter_denylist_and_alwayses)
                    .filter(|f: &Feature| {
                        !optional_dep_used_with_dep_syntax_outside_of_implicit_feature
                            .contains(f.0.as_str())
                    }),
            );
        }

        features.extend(
            fetch_features(package)
                .filter(filter_denylist_and_alwayses)
                .filter(|f: &Feature| !implicit_features.contains(f.0.as_str())),
        );

        features.extend(
            package
                .extra_features
                .iter()
                .filter(|&x| filter_denylist_and_alwayses(x))
                .cloned(),
        );
    } else {
        // allowlist cannot be mixed with denylist or any of the other above options,
        // no need to filter
        features.extend(package.allowlist.iter().cloned())
    };

    let implications = build_intra_package_implications(package);
    let mut seen_closures = HashSet::new();
    let mut feature_sets = vec![];

    let max_combination_size = package.max_combination_size.unwrap_or(features.len());
    for n in 0..=max_combination_size {
        'outer: for feature_set in features.iter().combinations(n) {
            // Check `skip_feature_sets` against the raw combination before
            // transitive expansion so crates manually skipping implied pairs
            // (e.g. `skip_feature_sets = [["b", "a"]]` when `b = ["a"]`) do not
            // accidentally skip `["b"]`.
            'inner: for skip_feature_set in &package.skip_feature_sets {
                for feature in skip_feature_set.iter() {
                    if !feature_set.contains(&feature) {
                        // skip_feature_set does not match
                        continue 'inner;
                    }
                }
                // skip_feature_set matches: do not add it to feature_sets
                continue 'outer;
            }

            // Iterating `n = 0..=max_combination_size` visits smaller
            // combinations first, so deduplicating by transitive closure keeps
            // `[b]` and drops `[a, b]` when `b = ["a"]`. This preserves full
            // feature coverage even when `max_combination_size` is smaller than
            // an implication chain. Include `always_include_features` in the
            // closure so features they imply are deduplicated as well.
            let closure = transitive_closure(
                feature_set
                    .iter()
                    .map(|f| f.0.as_str())
                    .chain(package.always_include_features.iter().map(|f| f.0.as_str())),
                &implications,
            );
            if !seen_closures.insert(closure) {
                continue;
            }

            feature_sets.push(
                feature_set
                    .into_iter()
                    .chain(package.always_include_features.iter())
                    .cloned()
                    .collect(),
            );
        }
    }

    feature_sets
}

/// Builds a map from each feature to the intra-package features it directly
/// implies.
///
/// Ignores `dep:*` dependency-only activations, non-optional `crate/feat`
/// entries, and weak `crate?/feat` entries. When `crate/feat` names an
/// optional dependency with a matching feature in `feature_map`, Cargo also
/// activates that intra-package `crate` feature.
fn build_intra_package_implications(
    package: &crate::cargo_metadata::Package,
) -> HashMap<&str, Vec<&str>> {
    let optional_deps: HashSet<&str> = package
        .dependencies
        .iter()
        .filter_map(Dependency::as_feature_name)
        .collect();

    package
        .feature_map
        .iter()
        .map(|(feature, entries)| {
            let implied = entries
                .iter()
                .filter_map(|entry| {
                    if entry.starts_with("dep:") {
                        None
                    } else if let Some((dep, _)) = entry.split_once('/') {
                        (!dep.ends_with('?')
                            && optional_deps.contains(dep)
                            && package.feature_map.contains_key(dep))
                        .then_some(dep)
                    } else {
                        Some(entry.0.as_str())
                    }
                })
                .collect();
            (feature.as_str(), implied)
        })
        .collect()
}

/// Computes the transitive closure of `initial` under `implications`.
///
/// Uses a `BTreeSet` for a deterministic, hashable key and tracks visited
/// features so cycles in `feature_map` terminate cleanly.
fn transitive_closure<'a>(
    initial: impl IntoIterator<Item = &'a str>,
    implications: &HashMap<&'a str, Vec<&'a str>>,
) -> BTreeSet<&'a str> {
    let mut closure = BTreeSet::new();
    let mut stack: Vec<&'a str> = initial.into_iter().collect();
    while let Some(feat) = stack.pop() {
        if closure.insert(feat) {
            if let Some(implied) = implications.get(feat) {
                stack.extend(implied.iter().copied());
            }
        }
    }
    closure
}

fn fetch_optional_dependencies(
    package: &crate::cargo_metadata::Package,
) -> impl Iterator<Item = Feature> + '_ {
    package
        .dependencies
        .iter()
        .filter_map(Dependency::as_feature)
}

fn fetch_features(package: &crate::cargo_metadata::Package) -> impl Iterator<Item = Feature> + '_ {
    package
        .features
        .iter()
        .filter(|key| key != "default")
        // Some crates use "__" to indicate internal features
        .filter(|key| !key.starts_with("__"))
        .cloned()
}

impl Dependency {
    fn as_feature_name(&self) -> Option<&str> {
        self.optional
            .then(|| self.rename.as_deref().unwrap_or(&self.name))
    }

    fn as_feature(&self) -> Option<Feature> {
        self.as_feature_name().map(str::to_owned).map(Feature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cargo_metadata::Package;
    use std::path::PathBuf;

    fn test_package(
        feature_defs: &[(&str, &[&str])],
        deps: &[(&str, Option<&str>, bool)],
    ) -> Package {
        let features = FeatureList(
            feature_defs
                .iter()
                .map(|(name, _)| Feature((*name).to_owned()))
                .collect(),
        );
        let feature_map = feature_defs
            .iter()
            .map(|(name, implied)| {
                (
                    (*name).to_owned(),
                    FeatureList(implied.iter().map(|f| Feature((*f).to_owned())).collect()),
                )
            })
            .collect();
        let dependencies = deps
            .iter()
            .map(|(name, rename, optional)| Dependency {
                name: (*name).to_owned(),
                rename: rename.map(str::to_owned),
                optional: *optional,
            })
            .collect();

        Package {
            id: "test-id".to_owned(),
            name: "test".to_owned(),
            manifest_path: PathBuf::from("Cargo.toml"),
            dependencies,
            features,
            feature_map,
            skip_package: false,
            skip_feature_sets: vec![],
            skip_optional_dependencies: false,
            allowlist: FeatureList::default(),
            denylist: HashSet::new(),
            extra_features: FeatureList::default(),
            always_include_features: FeatureList::default(),
            max_combination_size: None,
        }
    }

    fn as_strs(sets: &[FeatureList]) -> Vec<Vec<&str>> {
        sets.iter()
            .map(|set| set.iter().map(|f| f.0.as_str()).collect())
            .collect()
    }

    #[test]
    fn transitive_chain_keeps_smaller_combination_with_max_combination_size() {
        // Mirrors boa-dev/temporal: 5-feature chain plus 2 orthogonal features.
        let mut pkg = test_package(
            &[
                ("default", &["sys-local"]),
                ("log", &["dep:log"]),
                ("compiled_data", &["tzdb"]),
                ("sys", &["std", "compiled_data", "dep:web-time"]),
                ("sys-local", &["sys", "dep:iana-time-zone"]),
                ("tzdb", &["std", "timezone_provider/tzif"]),
                ("std", &[]),
                ("float64_representable_durations", &[]),
            ],
            &[
                ("log", None, true),
                ("web-time", None, true),
                ("iana-time-zone", None, true),
                ("timezone_provider", None, false),
            ],
        );
        pkg.denylist.insert(Feature("default".to_owned()));
        pkg.max_combination_size = Some(4);

        let sets = fetch_feature_sets(&pkg);
        // 6 chain states * 4 orthogonal subsets = 24 distinct effective sets (down from 99).
        assert_eq!(sets.len(), 24);
        // `sys-local` and its combinations with orthogonal features are preserved
        // even though the full chain has 5 features (> max_combination_size = 4).
        let strs = as_strs(&sets);
        assert!(strs.contains(&vec!["sys-local"]));
        assert!(strs.contains(&vec!["log", "sys-local", "float64_representable_durations"]));
        assert!(!strs.contains(&vec!["sys", "sys-local"]));
    }

    #[test]
    fn cycles_and_self_loops_terminate_and_deduplicate() {
        let pkg = test_package(&[("a", &["b", "a"]), ("b", &["a"]), ("c", &[])], &[]);

        let sets = fetch_feature_sets(&pkg);
        assert_eq!(
            as_strs(&sets),
            vec![vec![], vec!["a"], vec!["c"], vec!["a", "c"]]
        );
    }

    #[test]
    fn ignores_dep_and_non_optional_or_weak_cross_crate_entries() {
        let pkg = test_package(
            &[
                ("opt_c", &["dep:opt_c"]),
                ("opt_d", &["dep:opt_d", "non_opt"]),
                ("opt_e", &["dep:opt_e"]),
                ("non_opt", &[]),
                ("uses_dep", &["dep:opt_d"]),
                ("uses_non_opt", &["non_opt/feat"]),
                ("uses_weak_opt", &["opt_c?/feat"]),
                ("uses_strong_opt", &["opt_c/feat"]),
                ("uses_renamed_opt", &["opt_e/feat"]),
                ("uses_implicit_opt", &["opt_c"]),
            ],
            &[
                ("opt_c", None, true),
                ("opt_d", None, true),
                ("opt_e_pkg", Some("opt_e"), true),
                ("non_opt", None, false),
            ],
        );

        let sets = fetch_feature_sets(&pkg);
        let strs = as_strs(&sets);
        // `dep:opt_d` activates only the dependency, not the explicit `opt_d` feature.
        assert!(strs.contains(&vec!["opt_d", "uses_dep"]));
        // Bare reference to implicit optional-dep feature `opt_c` deduplicates `[opt_c, uses_implicit_opt]`.
        assert!(strs.contains(&vec!["uses_implicit_opt"]));
        assert!(!strs.contains(&vec!["opt_c", "uses_implicit_opt"]));
        // Strong `opt_c/feat` (and renamed `opt_e/feat`) enables the optional-dep feature.
        assert!(strs.contains(&vec!["uses_strong_opt"]));
        assert!(!strs.contains(&vec!["opt_c", "uses_strong_opt"]));
        assert!(strs.contains(&vec!["uses_renamed_opt"]));
        assert!(!strs.contains(&vec!["opt_e", "uses_renamed_opt"]));
        // Weak `opt_c?/feat` does NOT enable `opt_c`, so `[opt_c, uses_weak_opt]` must stay.
        assert!(strs.contains(&vec!["opt_c", "uses_weak_opt"]));
        // Non-optional `non_opt/feat` does NOT enable intra-package feature `non_opt`.
        assert!(strs.contains(&vec!["non_opt", "uses_non_opt"]));
    }

    #[test]
    fn always_include_deduplicates_implied_features() {
        let mut pkg = test_package(&[("a", &[]), ("b", &["a"]), ("c", &[])], &[]);
        pkg.always_include_features = FeatureList(vec![Feature("b".to_owned())]);

        let sets = fetch_feature_sets(&pkg);
        assert_eq!(as_strs(&sets), vec![vec!["b"], vec!["c", "b"]]);
    }

    #[test]
    fn skip_feature_sets_matches_raw_combinations_for_backcompat() {
        let mut pkg = test_package(&[("a", &[]), ("b", &["a"])], &[]);
        pkg.skip_feature_sets = vec![FeatureList(vec![
            Feature("b".to_owned()),
            Feature("a".to_owned()),
        ])];

        let sets = fetch_feature_sets(&pkg);
        assert_eq!(as_strs(&sets), vec![vec![], vec!["a"], vec!["b"]]);
    }
}
