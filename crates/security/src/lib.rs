pub mod authorization;
pub mod codesign;
pub mod constants;
pub mod cssm;
pub mod file_keychain;
pub mod keychain;
pub mod keys;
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
}

fn key_symbols() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    let keys = keychain::KEYS
        .iter()
        .chain(trust::KEYS)
        .chain(transport::KEYS);
    let defined: std::collections::HashSet<_> = keys.clone().map(|(name, _)| *name).collect();
    keys.chain(
        constants::KEYS
            .iter()
            .filter(move |(name, _)| !defined.contains(*name)),
    )
}

/// The `kSec*` key globals, each a cell holding an `NSString *`.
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
