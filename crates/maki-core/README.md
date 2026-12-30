# maki-core

MAKI parses FHIR Shorthand (FSH) and exports FHIR resources from projects.
All Maki crates share the CLI version. To use the full library from GitHub:

```toml
maki-core = { git = "https://github.com/octofhir/maki", tag = "v0.0.8" }
```

Set `default-features = false`
to use the parser without the `project` feature and its package manager.

## Build a project offline

With the default features and a Tokio runtime, use a directory containing
`maki.yaml` with a `build` section and FSH files under `input/fsh`.

```rust
use maki_core::canonical::CanonicalManagerConfig;
use maki_core::export::{BuildOptions, BuildOrchestrator};
use maki_core::ConfigLoader;
use std::path::Path;

async fn build(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let config = ConfigLoader::load(None, Some(root))?;
    let options = BuildOptions {
        input_dir: root.join("input/fsh"),
        output_dir: root.join("fsh-generated"),
        use_cache: false,
        ..Default::default()
    };
    let store = CanonicalManagerConfig::load().await?;
    let result = BuildOrchestrator::new(config, options).build_offline(store).await?;
    if result.stats.has_errors() {
        return Err("FSH export reported errors".into());
    }
    Ok(())
}
```

Install the exact core and dependency versions in the supplied canonical
store before running. For example, FHIR 4.0.1 needs `hl7.fhir.r4.core@4.0.1`.
This check verifies package availability. Resolution uses the store's existing
priorities, so use an isolated store when multiple versions overlap.

The existing `build()` method uses MAKI's own store and may install packages
when HTTP support is enabled in the canonical manager.

## License

MIT OR Apache-2.0
