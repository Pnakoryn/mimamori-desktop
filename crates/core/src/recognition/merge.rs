//! Which names a series takes over from a metadata provider (mimamori `merge.go`).

use std::collections::{HashMap, HashSet};

use super::normalize::{Level, normalize};

/// The names of an entry that a series can take over from a metadata provider: those whose
/// normalised form is not one of the series' own titles (`have`) and that the provider does
/// not repeat. Order is kept. Several providers' titles are merged by feeding each one's
/// result back as `have`.
#[must_use]
pub fn merge_names(have: &[String], names: &[String]) -> Vec<String> {
    let mut taken: HashSet<String> = have.iter().map(|h| normalize(h, Level::Full)).collect();
    let mut out = Vec::new();
    for n in names {
        let n = n.trim();
        let key = normalize(n, Level::Full);
        if n.is_empty() || key.is_empty() || taken.contains(&key) {
            continue;
        }
        taken.insert(key);
        out.push(n.to_owned());
    }
    out
}

/// Decides which names each series takes over from a provider when many series are merged
/// at once. `have` holds every series' own titles, `names` the provider's candidates. A name
/// is taken only when it is unique: no other series has it among its titles and the
/// provider does not offer it to another series too. A name shared by two series (a
/// franchise's common title, "Fate/Zero" and its recap) would make both ambiguous, and
/// recognition would decline the match. The result keeps the order of `names`.
#[must_use]
#[allow(clippy::implicit_hasher)] // the AniList sync builds plain maps
pub fn merge_catalog_names(
    have: &HashMap<i64, Vec<String>>,
    names: &HashMap<i64, Vec<String>>,
) -> HashMap<i64, Vec<String>> {
    let mut owners: HashMap<String, HashSet<i64>> = HashMap::new();
    for (&id, ts) in have.iter().chain(names) {
        for t in ts {
            let key = normalize(t, Level::Full);
            if !key.is_empty() {
                owners.entry(key).or_default().insert(id);
            }
        }
    }
    let mut out: HashMap<i64, Vec<String>> = HashMap::new();
    for (&id, ts) in names {
        let own = have.get(&id).map_or(&[][..], Vec::as_slice);
        for n in merge_names(own, ts) {
            if owners
                .get(&normalize(&n, Level::Full))
                .is_some_and(|o| o.len() == 1)
            {
                out.entry(id).or_default().push(n);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn merge_catalog_names_takes_only_unique_names() {
        let have = HashMap::from([
            (1, v(&["Fate/Zero", "Fate Zero Main"])),
            (2, v(&["Fate/Zero Recap"])),
            (3, v(&["Other"])),
        ]);
        let names = HashMap::from([
            // Its own title; another series' title.
            (
                1,
                v(&["Fate Zero", "Unique One", "Shared Alias", "fate/zero recap"]),
            ),
            // Offered to two series.
            (2, v(&["Shared Alias", "Unique Two", "  "])),
        ]);
        let got = merge_catalog_names(&have, &names);
        assert_eq!(got.get(&1), Some(&v(&["Unique One"])));
        assert_eq!(got.get(&2), Some(&v(&["Unique Two"])));
        assert!(
            got.get(&3).is_none_or(Vec::is_empty),
            "series 3 takes {:?}",
            got.get(&3)
        );
    }

    #[test]
    fn merge_names_keeps_order_and_drops_repeats() {
        let got = merge_names(
            &v(&["Steins;Gate"]),
            &v(&["Steins Gate", " B ", "b", "", "A"]),
        );
        assert_eq!(got, v(&["B", "A"]));
    }
}
