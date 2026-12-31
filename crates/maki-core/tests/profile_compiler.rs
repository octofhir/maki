#![cfg(feature = "project")]
use maki_core::export::profile_compiler::{ProfileRequest, ProfileSource, compile_profiles};
use serde_json::{Value, json};
use std::fs;

fn compile(version: &str, sources: &[&str]) -> Value {
    // A real on-disk package layout, independent of any downloaded packages.
    let home = tempfile::tempdir().unwrap();
    let release = match version {
        "5.0.0" => "r5",
        "6.0.0-ballot5" => "r6",
        _ => "r4",
    };
    let package = format!("hl7.fhir.{release}.core");
    let dir = home
        .path()
        .join(format!(".fhir/packages/{package}#{version}/package"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("package.json"),
        json!({
            "name":package,"version":version,"type":"fhir.core",
            "canonical":"http://hl7.org/fhir","fhir-version-list":[version]
        })
        .to_string(),
    )
    .unwrap();
    for (ty, fields) in [
        (
            "Patient",
            vec![
                ("name", "HumanName", "*"),
                ("birthDate", "date", "1"),
                ("gender", "code", "1"),
                ("multipleBirth[x]", "integer", "1"),
                ("identifier", "Identifier", "*"),
            ],
        ),
        (
            "Observation",
            vec![
                ("subject", "Reference", "1"),
                ("effective[x]", "dateTime", "1"),
            ],
        ),
        (
            "Extension",
            vec![
                ("extension", "Extension", "*"),
                ("url", "uri", "1"),
                ("value[x]", "string", "1"),
            ],
        ),
        ("Identifier", vec![("system", "uri", "1")]),
        ("HumanName", vec![("family", "string", "1")]),
    ] {
        let mut elements = vec![json!({"id":ty,"path":ty,"min":0,"max":"*"})];
        for (name, code, max) in fields {
            let path = format!("{ty}.{name}");
            elements.push(json!({"id":path,"path":path,"min":0,"max":max,"type":[{"code":code}],"short":"Inherited"}))
        }
        let value = json!({
            "resourceType":"StructureDefinition","id":ty,"name":ty,"url":format!("http://hl7.org/fhir/StructureDefinition/{ty}"),
            "status":"active","abstract":false,"type":ty,"fhirVersion":version,"purpose":"Inherited",
            "kind":if matches!(ty,"Patient"|"Observation"){"resource"}else{"complex-type"},
            "derivation":"specialization","snapshot":{"element":elements}
        });
        fs::write(
            dir.join(format!("StructureDefinition-{ty}.json")),
            value.to_string(),
        )
        .unwrap();
    }
    let request = ProfileRequest {
        fhir_version: version.into(),
        canonical: "https://example.org/fhir".into(),
        files: sources
            .iter()
            .enumerate()
            .map(|(i, text)| ProfileSource {
                name: format!("{i}.fsh"),
                text: text.to_string(),
            })
            .collect(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    match runtime.block_on(compile_profiles(request, &dir)) {
        Ok(profiles) => json!({"profiles":profiles}),
        Err(error) => json!({"diagnostics":[error]}),
    }
}

#[test]
fn shared_rules_expand_across_files_and_preserve_author_metadata() {
    let result = compile(
        "4.0.1",
        &[
            "Profile: ClinicPatient\nParent: $Patient\n* ^url = \"https://clinic/test\" // canonical\n* insert Common\n* insert Required(name)\n* name ^short = \"See https://a.test // note\" // comment",
            "Alias: $Patient = http://hl7.org/fhir/StructureDefinition/Patient\nRuleSet: Required(field)\n* {field} 1.. MS // rule\nRuleSet: Common\n* birthDate 1..1",
        ],
    );
    assert!(result["profiles"].is_array(), "{result}");
    let profile = &result["profiles"][0];
    assert_eq!(profile["id"], "ClinicPatient");
    assert_eq!(profile["url"], "https://clinic/test");
    assert_eq!(profile["status"], "draft");
    assert!(profile.get("purpose").is_none() && profile.get("snapshot").is_none());
    let elements = &profile["differential"]["element"];
    assert_eq!(
        elements[0],
        json!({"id":"Patient.birthDate","path":"Patient.birthDate","min":1,"max":"1"})
    );
    assert_eq!(
        elements[1],
        json!({"id":"Patient.name","path":"Patient.name","min":1,"mustSupport":true,"short":"See https://a.test // note"})
    );
}
#[test]
fn diagnostics_report_original_file_and_line_and_never_return_partial_output() {
    for rule in [
        "* burthDate 1..1",
        "* insert Missing",
        "* birthDate 3..1",
        "* name 1..oops",
        "* name unknown",
        "* name ^unknownField = true",
    ] {
        let result = compile(
            "4.0.1",
            &[
                "Profile: A\nParent: Patient\n* name MS",
                &format!("\n// Header\nProfile: B\nParent: Patient\n{rule}"),
            ],
        );
        assert!(result.get("profiles").is_none(), "{rule}: {result}");
        let diagnostic = &result["diagnostics"][0];
        assert_eq!(diagnostic["file"], 1, "{rule}: {result}");
        assert_eq!(diagnostic["line"], 5, "{rule}: {result}");
    }
}

#[test]
fn references_and_parent_resolution_use_local_canonical_urls_regardless_of_file_order() {
    let result = compile(
        "4.0.1",
        &[
            "Profile: Child\nParent: CorePatient\n* name 1..1",
            "Profile: VitalSigns\nParent: Observation\n* subject 1.. MS\n* subject only Reference(CorePatient)\n* effective[x] 1..\n* effective[x] only dateTime",
            "Profile: CorePatient\nParent: Patient\nId: core-patient\n* ^url = \"https://test/core\"\n* name 1.. MS",
        ],
    );
    let profiles = result["profiles"]
        .as_array()
        .unwrap_or_else(|| panic!("{result}"));
    let vital = profiles.iter().find(|p| p["name"] == "VitalSigns").unwrap();
    assert_eq!(
        vital["differential"]["element"][0]["type"],
        json!([{"code":"Reference","targetProfile":["https://test/core"]}])
    );
    let child = profiles.iter().find(|p| p["name"] == "Child").unwrap();
    assert_eq!(child["baseDefinition"], "https://test/core");
    assert_eq!(child["differential"]["element"][0]["max"], "1");
}
#[test]
fn versions_use_release_specific_local_packages() {
    for version in ["4.0.1", "5.0.0", "6.0.0-ballot5"] {
        let result = compile(
            version,
            &["Profile: PatientProfile\nParent: Patient\n* name MS"],
        );
        assert_eq!(result["profiles"][0]["fhirVersion"], version, "{result}");
        assert_eq!(
            result["profiles"][0]["url"],
            "https://example.org/fhir/StructureDefinition/PatientProfile"
        );
    }
    let result = compile("4.3.0", &["Profile: Foo\nParent: Patient"]);
    assert!(result.get("diagnostics").is_some());
}
#[test]
fn extension_has_compact_differential_and_explicit_context() {
    let result = compile(
        "4.0.1",
        &[
            "Extension: PatientAlias\nParent: Extension\nId: patient-alias\nContext: Patient\n* ^url = \"https://test/alias\"\n* extension ..0\n* url = \"https://test/alias\" (exactly)\n* value[x] 1..\n* value[x] only string",
        ],
    );
    let p = &result["profiles"][0];
    assert_eq!(
        p["context"],
        json!([{"type":"element","expression":"Patient"}]),
        "{result}"
    );
    assert_eq!(
        p["differential"]["element"],
        json!([
            {"id":"Extension.extension","path":"Extension.extension","max":"0"},
            {"id":"Extension.url","path":"Extension.url","fixedUri":"https://test/alias"},
            {"id":"Extension.value[x]","path":"Extension.value[x]","min":1,"type":[{"code":"string"}]}
        ])
    );
}

#[test]
fn slices_exact_literals_and_constraints_survive_export() {
    let result = compile(
        "4.0.1",
        &[r#"Profile: PatientId
Parent: Patient
* identifier ^slicing.discriminator[0].type = #value
* identifier ^slicing.discriminator[0].path = "system"
* identifier ^slicing.rules = #open
* identifier contains mrn 1..1 MS
* identifier[mrn].system = "https://test/mrn" (exactly)
* gender = #female (exactly)
* obeys id-1

Invariant: id-1
Description: "Requires at least one identifier"
Expression: "identifier.exists()"
Severity: #error"#],
    );
    let rows = result["profiles"][0]["differential"]["element"]
        .as_array()
        .unwrap_or_else(|| panic!("{result}"));
    let get = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(
        get("Patient")["constraint"][0]["expression"],
        "identifier.exists()"
    );
    assert_eq!(
        get("Patient.identifier")["slicing"],
        json!({"discriminator":[{"type":"value","path":"system"}],"rules":"open"})
    );
    assert_eq!(get("Patient.identifier:mrn")["mustSupport"], true);
    assert_eq!(
        get("Patient.identifier:mrn.system")["fixedUri"],
        "https://test/mrn"
    );
    assert_eq!(get("Patient.gender")["fixedCode"], "female");
}

#[test]
fn malformed_or_unresolved_sources_fail_closed() {
    for text in [
        "Profile: Broken\nParent: MissingParent\n* name MS",
        "Profile: Broken\nParent: Patient\n* name.missing 1..1",
        "Profile: Broken\nParent: Patient\n* gender 2..*",
        "Profile: Broken\nParent: Observation\n* subject only Reference(UnknownPatient)",
        "Profile: Broken\nParent: Patient\n* insert Missing",
        "ValueSet: Unsupported\n* include codes from system http://test",
    ] {
        let result = compile("4.0.1", &[text]);
        assert!(result.get("diagnostics").is_some(), "{text}: {result}");
        assert!(result.get("profiles").is_none());
    }
}

#[test]
fn preserve_source_name_and_url_while_generating_a_valid_id() {
    let result = compile(
        "4.0.1",
        &["\u{feff}Profile: Clinic_Patient\r\nParent: Patient\r\n* name MS"],
    );
    let sd = &result["profiles"][0];
    assert_eq!(sd["id"], "Clinic-Patient", "{result}");
    assert_eq!(sd["name"], "Clinic_Patient");
    assert_eq!(
        sd["url"],
        "https://example.org/fhir/StructureDefinition/Clinic_Patient"
    );
}

#[test]
fn value_only_extension_precludes_nested_extensions() {
    let result = compile(
        "4.0.1",
        &["Extension: PatientAlias\nContext: Patient\n* value[x] 1..1\n* value[x] only string"],
    );
    let rows = &result["profiles"][0]["differential"]["element"];
    assert_eq!(
        rows[0],
        json!({"id":"Extension.extension","path":"Extension.extension","max":"0"}),
        "{result}"
    );
    assert_eq!(rows[2]["min"], 1);
}

#[test]
fn nested_members_keep_their_parent_and_source_location() {
    for header in ["* name MS", "* name"] {
        let result = compile(
            "4.0.1",
            &[&format!(
                "Profile: ClinicPatient\nParent: Patient\n{header}\n  * family 1..1"
            )],
        );
        assert!(
            result["profiles"][0]["differential"]["element"]
                .as_array()
                .unwrap_or_else(|| panic!("{result}"))
                .iter()
                .any(|e| e["id"] == "Patient.name.family" && e["min"] == 1)
        );
    }
    let result = compile(
        "4.0.1",
        &["Profile: ClinicPatient\nParent: Patient\n* name MS\n  * birthDate MS"],
    );
    assert_eq!(result["diagnostics"][0]["line"], 4);
}

// Regression cases adapted from FHIR/sushi #1663 and #471.
#[test]
fn child_cannot_weaken_a_parent_through_caret_rules_or_an_intermediate_profile() {
    for (base, invalid) in [
        ("* name MS", "* name ^mustSupport = false"),
        ("* name 1..1", "* name 0..1"),
        ("* name 1..1", "* name 1..*"),
        (
            "* gender ^binding.strength = #required",
            "* gender ^binding.strength = #example",
        ),
        (
            "* identifier ^slicing.rules = #closed\n* identifier contains mrn 1..1",
            "* identifier contains other 0..1",
        ),
    ] {
        let result = compile(
            "4.0.1",
            &[
                &format!("Profile: Primary\nParent: Patient\n{base}"),
                "Profile: Intermediate\nParent: Primary\n* birthDate MS",
                &format!("Profile: Secondary\nParent: Intermediate\n{invalid}"),
            ],
        );
        let err = &result["diagnostics"][0];
        assert_eq!(err["file"], 2, "{invalid}: {result}");
        assert_eq!(err["line"], 3, "{invalid}: {result}");
    }
}

// FHIR/sushi #1666. Explicit MS on a slice member is significant in a differential.
#[test]
fn explicit_support_on_a_slice_member_survives() {
    let result = compile(
        "4.0.1",
        &[
            "Profile: Primary\nParent: Patient\n* identifier ^slicing.rules = #closed\n* identifier contains mrn 1..1\n* identifier.system MS\n* identifier[mrn].system MS",
        ],
    );
    for id in ["Patient.identifier.system", "Patient.identifier:mrn.system"] {
        assert!(
            result["profiles"][0]["differential"]["element"]
                .as_array()
                .unwrap_or_else(|| panic!("{result}"))
                .iter()
                .any(|e| e["id"] == id && e["mustSupport"] == true)
        );
    }
}

#[test]
fn zero_argument_rulesets_can_be_used_with_or_without_empty_parentheses() {
    for (definition, call) in [("Named()", "Named"), ("Named", "Named()")] {
        let result = compile(
            "4.0.1",
            &[&format!(
                "RuleSet: {definition}\n* name MS\nProfile: Primary\nParent: Patient\n* insert {call}"
            )],
        );
        assert_eq!(
            result["profiles"][0]["differential"]["element"][0]["mustSupport"], true,
            "{result}"
        );
    }
}

#[test]
fn year_only_dates_and_signed_integer_limits_keep_their_fhir_types() {
    let result = compile(
        "4.0.1",
        &[
            "Profile: Primary\nParent: Patient\n* birthDate = 1990\n* multipleBirthInteger = -2147483648",
        ],
    );
    let rows = &result["profiles"][0]["differential"]["element"];
    assert_eq!(rows[0]["patternDate"], "1990", "{result}");
    assert_eq!(rows[1]["slicing"]["rules"], "open", "{result}");
    assert_eq!(
        rows[2]["id"],
        "Patient.multipleBirth[x]:multipleBirthInteger"
    );
    assert_eq!(rows[2]["patternInteger"], -2147483648_i64, "{result}");
    for invalid in ["2147483648", "-2147483649"] {
        let result = compile(
            "4.0.1",
            &[&format!(
                "Profile: Primary\nParent: Patient\n* multipleBirthInteger = {invalid}"
            )],
        );
        assert!(result["diagnostics"].is_array(), "{result}");
    }
}

#[test]
fn ignore_block_comments_without_changing_source_lines_or_quoted_delimiters() {
    let result = compile(
        "4.0.1",
        &[
            "/* Header\n * name 0..0\n */\nProfile: A\nParent: Patient\n* name ^short = \"A /* label */\" /* inline */",
        ],
    );
    assert_eq!(
        result["profiles"][0]["differential"]["element"][0]["short"], "A /* label */",
        "{result}"
    );
    let result = compile(
        "4.0.1",
        &["Profile: A\nParent: Patient\n/* old\n* name MS\n*/\n* missing MS"],
    );
    assert_eq!(result["diagnostics"][0]["line"], 6);
}
