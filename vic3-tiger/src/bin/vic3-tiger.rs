use anyhow::Result;
use vic3_tiger::tiger;

fn main() -> Result<()> {
    tiger(env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_NAME"))
}
