//! Keep FSH authoring syntax intact through CST extraction and RuleSet expansion.
use maki_core::cst::{
    ast::{AstNode, Document, Rule},
    parse_fsh,
};

fn parse(source: &str) -> Document {
    let (tree, lex, errors) = parse_fsh(source);
    assert!(lex.is_empty(), "{lex:?}");
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(tree.text().to_string(), source);
    Document::cast(tree).unwrap()
}

#[test]
fn parent_keyword_is_a_type_until_the_end_of_the_clause() {
    let doc = parse(
        "Extension: AliasName\nParent: Extension\nId: alias-name\n* value[x] only string\n\
         Extension: Other\nParent: http://hl7.org/fhir/StructureDefinition/Extension\n\
         Profile: LocalSet\nParent: ValueSet\n",
    );
    let extensions: Vec<_> = doc.extensions().collect();
    assert_eq!(extensions.len(), 2);
    assert_eq!(
        extensions[0].parent().unwrap().value().as_deref(),
        Some("Extension")
    );
    assert_eq!(extensions[0].rules().count(), 1);
    assert_eq!(
        extensions[1].parent().unwrap().value().as_deref(),
        Some("http://hl7.org/fhir/StructureDefinition/Extension")
    );
    assert_eq!(
        doc.profiles()
            .next()
            .unwrap()
            .parent()
            .unwrap()
            .value()
            .as_deref(),
        Some("ValueSet")
    );
}

#[test]
fn only_type_alternatives_are_top_level_keywords() {
    let doc = parse(
        "Profile: Example\nParent: Observation\n\
         * subject only Reference(CorePatient or Organization) // or more\n\
         * value[x] only Identifier or\n  CodeableReference(CorePatient) or Period\n",
    );
    let types: Vec<_> = doc
        .profiles()
        .next()
        .unwrap()
        .rules()
        .filter_map(|r| {
            if let Rule::Only(only) = r {
                Some(only.types())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(types[0], ["Reference(CorePatient or Organization)"]);
    assert_eq!(
        types[1],
        ["Identifier", "CodeableReference(CorePatient)", "Period"]
    );
}

#[test]
fn parameters_and_insert_arguments_exclude_delimiters() {
    let doc = parse(
        "RuleSet: Limit(path, min, max)\n* {path} {min}..{max} MS\n\
         Profile: P\nParent: Patient\n* insert Limit(name.family,\n  1, 1)\n* insert Label([[Given, family]])\n",
    );
    assert_eq!(
        doc.rule_sets().next().unwrap().parameters(),
        ["path", "min", "max"]
    );
    let profile = doc.profiles().next().unwrap();
    let mut inserts = profile.rules();
    let Rule::Insert(insert) = inserts.next().unwrap() else {
        panic!("Expected insert")
    };
    assert_eq!(insert.arguments(), ["name.family", "1", "1"]);
    let Rule::Insert(label) = inserts.next().unwrap() else {
        panic!("Expected insert")
    };
    assert_eq!(label.arguments(), ["Given, family"]);
}

#[cfg(feature = "project")]
#[test]
fn ruleset_processor_retains_paths_flags_and_parameterized_cardinalities() {
    use maki_core::export::ruleset_integration::RuleSetProcessor;
    let doc = parse(
        "RuleSet: Limit(path, min, max)\n\
         * {path} {min}..{max} MS\n\
         * {path} ^short = \"A name\"\n\
         * identifier 1..* MS\n\
         * active MS // human note\n\
         * name 1..*\n  * given MS\n\
         * generalPractitioner only Reference(CorePatient)\n\
         * gender = #female (exactly)\n\
         Profile: Demo\nParent: Patient\n* insert Limit(name.family, 1, 1)\n",
    );
    let files = [("demo.fsh".into(), doc.syntax().clone())];
    let mut processor = RuleSetProcessor::new();
    processor.collect_rulesets(&files).unwrap();
    let out = processor.expand_all_inserts(&files).unwrap();
    assert_eq!(
        out["Demo"],
        [
            "* name.family 1..1 MS",
            "* name.family ^short = \"A name\"",
            "* identifier 1..* MS",
            "* active MS",
            "* name 1..*",
            "* name.given MS",
            "* generalPractitioner only Reference(CorePatient)",
            "* gender = #female (exactly)"
        ]
    );
}
