//! SUSHI 3.16.5 structure metadata examples, using a miniature offline R4 package.
#![cfg(feature = "project")]

use maki_core::{
    CanonicalFacade, CanonicalOptions, DefinitionSession, FhirRelease, Package, ProfileExporter,
    canonical::CanonicalManagerConfig,
    cst::{
        ast::{AstNode, Profile},
        parse_fsh,
    },
    export::ExtensionExporter,
    semantic::AliasTable,
};
use serde_json::json;
use std::{fs, path::Path, sync::Arc};
use tokio::sync::RwLock;

const BASE: &str = "https://example.org/ig";

async fn session(temp: &Path) -> Arc<DefinitionSession> {
    let package = temp.join("package");
    fs::create_dir(&package).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"hl7.fhir.r4.core","version":"4.0.1","fhirVersions":["4.0.1"]}"#,
    )
    .unwrap();
    for (name, kind, paths) in [
        ("Patient", "resource", vec!["Patient", "Patient.name"]),
        (
            "Extension",
            "complex-type",
            vec![
                "Extension",
                "Extension.url",
                "Extension.extension",
                "Extension.value[x]",
            ],
        ),
    ] {
        let sd = json!({
            "resourceType":"StructureDefinition","name":name,"id":name,
            "url":format!("http://hl7.org/fhir/StructureDefinition/{name}"),
            "status":"active","type":name,"abstract":false,"kind":kind,
            "extension":[{"url":"http://hl7.org/fhir/StructureDefinition/structuredefinition-standards-status","valueCode":"normative"}],
            "contact":[{"name":"Original author"}],"meta":{"versionId":"3"},
            "purpose":"Parent purpose","title":"Parent title","publisher":"Parent publisher",
            "snapshot":{"element":paths.iter().map(|p| json!({"id":p,"path":p})).collect::<Vec<_>>()}
        });
        fs::write(
            package.join(format!("StructureDefinition-{name}.json")),
            sd.to_string(),
        )
        .unwrap();
    }
    let facade = CanonicalFacade::new(CanonicalOptions {
        config: Some(CanonicalManagerConfig::test_config(temp)),
        auto_install_core: false,
        quick_init: true,
        ..Default::default()
    })
    .await
    .unwrap();
    facade
        .manager()
        .load_from_directory(&package, None)
        .await
        .unwrap();
    Arc::new(facade.session([FhirRelease::R4]).await.unwrap())
}

fn parse<T: AstNode>(source: &str) -> T {
    let (root, lex, errors) = parse_fsh(source);
    assert!(lex.is_empty() && errors.is_empty(), "{lex:?} {errors:?}");
    root.children().find_map(T::cast).unwrap()
}

#[tokio::test]
async fn profiles_use_header_id_then_name_and_honor_url_override() {
    let temp = tempfile::tempdir().unwrap();
    let exporter = ProfileExporter::new(
        session(temp.path()).await,
        BASE.into(),
        None,
        None,
        None,
        AliasTable::new(),
        Arc::new(RwLock::new(Package::new())),
    )
    .await
    .unwrap();
    let source = parse::<Profile>("Profile: ClinicPatient\nParent: Patient\n");
    let legacy = exporter.export(&source).await.unwrap();
    assert_eq!(legacy.id.as_deref(), Some("clinic-patient"));

    let exporter = exporter.with_sushi_metadata();
    let patient = exporter.export(&source).await.unwrap();
    assert_eq!(patient.name, "ClinicPatient");
    assert_eq!(patient.id.as_deref(), Some("ClinicPatient"));
    assert_eq!(
        patient.url,
        format!("{BASE}/StructureDefinition/ClinicPatient")
    );
    for field in ["contact", "meta", "purpose"] {
        assert!(!patient.extras.contains_key(field));
    }
    let normalized = exporter
        .export(&parse("Profile: Clinic_Patient\nParent: Patient\n"))
        .await
        .unwrap();
    assert_eq!(normalized.id.as_deref(), Some("Clinic-Patient"));
    assert_eq!(
        normalized.url,
        format!("{BASE}/StructureDefinition/Clinic_Patient")
    );
    let named = exporter
        .export(&parse(
            "Profile: NamedPatient\nParent: Patient\nId: clinic.V2\n",
        ))
        .await
        .unwrap();
    assert_eq!(named.url, format!("{BASE}/StructureDefinition/clinic.V2"));

    let custom = exporter
        .export(&parse(
            r#"Profile: CustomPatient
Parent: Patient
Id: local-patient
* ^url = "https://example.org/custom"
* ^purpose = "Child purpose"
"#,
        ))
        .await
        .unwrap();
    assert_eq!(custom.url, "https://example.org/custom");
    assert_eq!(custom.id.as_deref(), Some("local-patient"));
    assert_eq!(custom.extras["purpose"], "Child purpose");
    assert_eq!(
        custom.base_definition.as_deref(),
        Some("http://hl7.org/fhir/StructureDefinition/Patient")
    );
}

#[tokio::test]
async fn extension_url_matches_the_fixed_uri_in_the_differential() {
    let temp = tempfile::tempdir().unwrap();
    let exporter = ExtensionExporter::new(session(temp.path()).await, BASE.into(), None)
        .await
        .unwrap()
        .with_sushi_metadata();
    let plain = exporter
        .export(&parse("Extension: ClinicExample\n"))
        .await
        .unwrap();
    assert_eq!(plain.id.as_deref(), Some("ClinicExample"));
    assert_eq!(
        plain.url,
        format!("{BASE}/StructureDefinition/ClinicExample")
    );
    assert_eq!(plain.status, "draft");
    assert!(plain.extension.is_none());
    assert!(plain.title.is_none() && plain.publisher.is_none());
    for field in ["contact", "meta", "purpose"] {
        assert!(!plain.extras.contains_key(field));
    }
    let ext = exporter
        .export(&parse(
            r#"Extension: ClinicExample
Id: clinic-ext
* ^url = "https://example.org/someExt"
* ^status = #active
"#,
        ))
        .await
        .unwrap();
    assert_eq!(ext.id.as_deref(), Some("clinic-ext"));
    assert_eq!(ext.url, "https://example.org/someExt");
    assert_eq!(ext.status, "active");
    let diff = ext.differential.unwrap();
    let url = diff
        .element
        .iter()
        .find(|e| e.path == "Extension.url")
        .unwrap();
    assert_eq!(url.fixed.as_ref().unwrap()["fixedUri"], ext.url);
}
