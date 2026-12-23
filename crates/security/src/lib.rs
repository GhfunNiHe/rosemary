pub mod codesign;
pub mod constants;
pub mod cssm;
pub mod keychain;
pub mod legacy;
mod requirement;
pub mod ssl;
pub mod status;
pub mod task;
pub mod trust;

exports::group! {
    codesign,
    cssm,
    keychain,
    legacy,
    ssl,
    status,
    task,
    trust,
}

/// The `kSec*` key globals, each a cell holding an `NSString *`.
///
/// Three tables rather than one because each module keeps its constants next to
/// the code that reads them; `constants` is the rest of what the Office
/// frameworks import, and [`cssm::data_symbols`] is the OIDs and GUIDs, which
/// are objects read in place rather than cells holding a pointer.
pub fn data_symbols() -> Vec<(String, u64)> {
    foundation::bootstrap();
    let mut symbols: Vec<_> = keychain::KEYS
        .iter()
        .chain(trust::KEYS)
        .chain(constants::KEYS)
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
