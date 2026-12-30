//! Run with cargo test --release -p maki-core --test export_throughput -- --ignored --nocapture
#![cfg(feature = "project")]

use maki_core::{
    canonical::CanonicalManagerConfig,
    config::UnifiedConfig,
    export::{BuildOptions, BuildOrchestrator},
};
use octofhir_canonical_manager::CanonicalManager;
use std::{fmt::Write, fs, path::PathBuf, time::Instant};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an installed R4 core package and runs five full exports"]
async fn export_thousand_observation_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let store = CanonicalManagerConfig::test_config(temp.path());
    let core = std::env::var_os("MAKI_R4_PACKAGE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap())
                .join(".fhir/packages/hl7.fhir.r4.core#4.0.1/package")
        });
    let manager = CanonicalManager::new(store.clone()).await.unwrap();
    manager
        .load_from_directory(&core, None)
        .await
        .expect("set MAKI_R4_PACKAGE to the directory containing package.json");
    drop(manager);
    let input_dir = temp.path().join("input/fsh");
    let output_dir = temp.path().join("out");
    fs::create_dir_all(&input_dir).unwrap();
    let mut source = String::new();
    for i in 0..1000 {
        writeln!(source, "Profile: MyProfile{i}\nParent: Observation\nTitle: \"Profile {i}\"\n* status 1..1 MS\n* code MS\n* subject 1..1\n").unwrap();
    }
    fs::write(input_dir.join("profiles.fsh"), source).unwrap();
    let config = UnifiedConfig {
        build: Some(serde_yaml::from_str("id: test.ig\nname: TestIG\ncanonical: http://example.org/fhir/test\nversion: 1.0.0\nstatus: draft\nfhirVersion: 4.0.1\nFSHOnly: true\n").unwrap()),
        ..Default::default()
    };
    let mut times = Vec::new();
    for _ in 0..5 {
        let options = BuildOptions {
            input_dir: input_dir.clone(),
            output_dir: output_dir.clone(),
            show_progress: false,
            use_cache: false,
            ..Default::default()
        };
        let config = config.clone();
        let start = Instant::now();
        let result = BuildOrchestrator::new(config, options)
            .build_offline(store.clone())
            .await
            .unwrap();
        times.push(start.elapsed());
        assert_eq!(result.stats.profiles, 1000);
        assert!(!result.stats.has_errors());
        for i in 0..1000 {
            let file = output_dir.join(format!("resources/StructureDefinition-MyProfile{i}.json"));
            let json: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(json["name"], format!("MyProfile{i}"));
            let elements = &json["differential"]["element"];
            assert_eq!(elements[0]["path"], "Observation.status");
            assert_eq!(elements[0]["mustSupport"], true);
            assert_eq!(elements[1]["path"], "Observation.code");
            assert_eq!(elements[1]["mustSupport"], true);
            assert_eq!(elements[2]["path"], "Observation.subject");
            assert_eq!(elements[2]["min"], 1);
            assert_eq!(elements[2]["max"], "1");
        }
    }
    times.sort_unstable();
    println!(
        "1000 profiles, 3000 rules, disk output. Median {:?}, runs {times:?}",
        times[2]
    );
}
