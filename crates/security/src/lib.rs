pub mod authorization;
pub mod codesign;
pub mod constants;
pub mod cssm;
pub mod file_keychain;
pub mod keychain;
pub mod keys;
pub mod legacy;
mod requirement;
pub mod status;
pub mod task;
pub mod transport;
pub mod trust;

exports::group! {
    authorization,
    codesign,
    cssm,
    file_keychain,
    keychain,
    keys,
    status,
    task,
    transport,
    trust,
    legacy_fallback,
}

// A legacy stub must neither replace a real binding nor appear twice in names().
mod legacy_fallback {
    use super::{codesign, file_keychain, keys, legacy, trust};

    fn implemented(name: &str) -> bool {
        codesign::symbol(name).is_some()
            || file_keychain::symbol(name).is_some()
            || keys::symbol(name).is_some()
            || trust::symbol(name).is_some()
    }

    pub const MODULE: exports::Module = exports::Module {
        names: || {
            let mut names = legacy::names();
            names.retain(|name| !implemented(name));
            names
        },
        symbol: |name| legacy::symbol(name).filter(|_| !implemented(name)),
        provide: |out| {
            legacy::provide(&mut exports::Denying {
                inner: out,
                deny: |symbol| symbol.strip_prefix('_').is_some_and(implemented),
            });
        },
        ..legacy::MODULE
    };
}

fn key_symbols() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    let keys = keychain::KEYS
        .iter()
        .chain(trust::KEYS)
        .chain(transport::KEYS);
    // The implementing module knows the value it expects in a query.
    let defined: std::collections::HashSet<_> = keys.clone().map(|(name, _)| *name).collect();
    keys.chain(
        constants::KEYS
            .iter()
            .filter(move |(name, _)| !defined.contains(*name)),
    )
}

/// The `kSec*` globals are cells holding an `NSString *`. CSSM objects are read in place.
pub fn data_symbols() -> Vec<(String, u64)> {
    foundation::bootstrap();
    let mut symbols: Vec<_> = key_symbols()
        .map(|(symbol, text)| {
            (
                (*symbol).to_string(),
                corefoundation::base::global_cell(
                    symbol,
                    foundation::notification::name_object(text),
                ),
            )
        })
        .collect();
    // `const SecRandomRef kSecRandomDefault = NULL`: a word the guest reads.
    let random = "_kSecRandomDefault";
    symbols.push((
        random.to_string(),
        corefoundation::base::global_cell(random, 0),
    ));
    symbols.extend(cssm::data_symbols());
    symbols
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_stubs_only_fill_missing_bindings() {
        let mut out = exports::Recording::default();
        provide(&mut out);
        let mut published = std::collections::HashSet::new();
        for (symbol_name, address) in &out.functions {
            let name = symbol_name.strip_prefix('_').unwrap();
            assert!(published.insert(name), "duplicate binding for {name}");
            assert_eq!(symbol(name), Some(*address), "{name}");
        }
        assert_eq!(names().len(), published.len());
        for name in legacy::names() {
            assert!(published.contains(name), "missing binding for {name}");
        }
        assert_eq!(
            symbol("SecPolicyCreateSSL"),
            trust::symbol("SecPolicyCreateSSL")
        );
    }
}
