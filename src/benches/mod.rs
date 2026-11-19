use std::path::PathBuf;

pub mod vic3;

pub fn bench_mods<'a>() -> impl Iterator<Item = (&'a str, &'a PathBuf)> {
    vic3::bench_mods()
}
