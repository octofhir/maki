//! Fishing - FHIR Resource Resolution with Priority
//!
//! Implements SUSHI's three-tier fishing pattern for resolving FHIR resources:
//! 1. **Package** - Local exports (resources already exported in this build)
//! 2. **Tank** - FSH definitions (in-memory parsed FSH resources)
//! 3. **FHIRDefs** - External FHIR packages via CanonicalFacade
//!
//! The key insight is that if a resource is found in the Tank (tier 2), we return
//! None rather than falling through to tier 3. This prevents external definitions
//! from being used when a local FSH definition exists but hasn't been exported yet.

use crate::canonical::{CanonicalResult, DefinitionSession};
use crate::export::fhir_types::{StructureDefinition, StructureDefinitionKind};
use crate::semantic::{FhirResource, ResourceType};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock; // Use async-aware RwLock
use tracing::{debug, trace};

#[cfg(test)]
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Runtime::new()
        .expect("create test runtime")
        .block_on(future)
}

/// Lightweight metadata for fast resource lookups without full export
///
/// This struct contains only the essential fields needed for dependency resolution
/// and quick lookups, making it much faster than full FHIR export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FishableMetadata {
    /// Resource ID (e.g., "patient-profile")
    pub id: String,
    /// Resource name (e.g., "PatientProfile")
    pub name: String,
    /// Canonical URL (e.g., "<http://example.org/fhir/StructureDefinition/patient-profile>")
    pub url: String,
    /// FHIR resource type (e.g., "StructureDefinition", "ValueSet")
    pub resource_type: String,
    /// For StructureDefinitions: "Profile", "Extension", "Logical"
    pub sd_type: Option<String>,
    /// Parent resource (for profiles and extensions)
    pub parent: Option<String>,
    /// Instance usage type (for instances)
    pub instance_usage: Option<String>,
}

/// FSH Tank - In-memory collection of parsed FSH resources
///
/// This represents all FSH definitions parsed from source files.
/// In SUSHI, this is called the "Tank" and contains the raw FSH definitions
/// before they're fully exported to FHIR JSON.
#[derive(Debug, Clone)]
pub struct FshTank {
    /// Resources indexed by ID
    resources_by_id: HashMap<String, FhirResource>,
    /// Resources indexed by canonical URL (if available)
    resources_by_url: HashMap<String, FhirResource>,
    /// Resources indexed by name (for flexible lookup)
    resources_by_name: HashMap<String, FhirResource>,
    /// Canonical base URL (from IG config)
    canonical_base: String,
}

impl Default for FshTank {
    fn default() -> Self {
        Self::new()
    }
}

impl FshTank {
    /// Create a new empty tank
    pub fn new() -> Self {
        Self {
            resources_by_id: HashMap::new(),
            resources_by_url: HashMap::new(),
            resources_by_name: HashMap::new(),
            canonical_base: "http://example.org/fhir".to_string(),
        }
    }

    /// Override the canonical base URL (e.g., from sushi-config)
    pub fn set_canonical_base(&mut self, base: String) {
        self.canonical_base = base;
    }

    /// Add a resource to the tank
    pub fn add_resource(&mut self, resource: FhirResource) {
        let id = resource.id.clone();

        // Index by ID
        self.resources_by_id.insert(id.clone(), resource.clone());

        // Index by name if available
        if let Some(name) = &resource.name {
            self.resources_by_name
                .insert(name.clone(), resource.clone());
        }

        // For Profiles, Extensions, ValueSets, CodeSystems - index by canonical URL
        // The canonical URL is typically constructed from metadata
        if let Some(url) = self.construct_canonical_url(&resource) {
            self.resources_by_url.insert(url, resource.clone());
        }
    }

    /// Construct canonical URL for a resource based on metadata
    fn construct_canonical_url(&self, resource: &FhirResource) -> Option<String> {
        // This is a simplified version - in reality, this would use
        // the configured canonical URL base from the IG configuration
        match resource.resource_type {
            ResourceType::Profile
            | ResourceType::Extension
            | ResourceType::ValueSet
            | ResourceType::CodeSystem => Some(format!(
                "{}/{}/{}",
                self.canonical_base,
                resource.resource_type.as_str(),
                resource.id
            )),
            _ => None,
        }
    }

    /// Check if a resource exists in the tank by identifier
    ///
    /// Returns true if found, which signals that we should NOT use external definitions
    pub fn contains(&self, identifier: &str, resource_types: &[ResourceType]) -> bool {
        // Try ID lookup
        if let Some(resource) = self.resources_by_id.get(identifier)
            && (resource_types.is_empty() || resource_types.contains(&resource.resource_type))
        {
            return true;
        }

        // Try URL lookup
        if let Some(resource) = self.resources_by_url.get(identifier)
            && (resource_types.is_empty() || resource_types.contains(&resource.resource_type))
        {
            return true;
        }

        // Try name lookup
        if let Some(resource) = self.resources_by_name.get(identifier)
            && (resource_types.is_empty() || resource_types.contains(&resource.resource_type))
        {
            return true;
        }

        false
    }

    /// Extract lightweight metadata from a FhirResource using the configured canonical base.
    fn extract_metadata(&self, resource: &FhirResource) -> FishableMetadata {
        extract_metadata_with_base(resource, &self.canonical_base)
    }

    /// Fish for a resource in the tank
    pub fn fish(&self, identifier: &str, resource_types: &[ResourceType]) -> Option<&FhirResource> {
        // Try ID lookup
        if let Some(resource) = self.resources_by_id.get(identifier)
            && (resource_types.is_empty() || resource_types.contains(&resource.resource_type))
        {
            return Some(resource);
        }

        // Try URL lookup
        if let Some(resource) = self.resources_by_url.get(identifier)
            && (resource_types.is_empty() || resource_types.contains(&resource.resource_type))
        {
            return Some(resource);
        }

        // Try name lookup
        if let Some(resource) = self.resources_by_name.get(identifier)
            && (resource_types.is_empty() || resource_types.contains(&resource.resource_type))
        {
            return Some(resource);
        }

        None
    }

    /// Get all resources of a specific type
    pub fn get_resources_by_type(&self, resource_type: ResourceType) -> Vec<&FhirResource> {
        self.resources_by_id
            .values()
            .filter(|r| r.resource_type == resource_type)
            .collect()
    }

    /// Get all resources
    pub fn all_resources(&self) -> Vec<&FhirResource> {
        self.resources_by_id.values().collect()
    }
}

impl ResourceType {
    fn as_str(&self) -> &'static str {
        match self {
            ResourceType::Profile => "StructureDefinition",
            ResourceType::Extension => "StructureDefinition",
            ResourceType::ValueSet => "ValueSet",
            ResourceType::CodeSystem => "CodeSystem",
            ResourceType::Instance => "Instance",
            ResourceType::Invariant => "Invariant",
            ResourceType::RuleSet => "RuleSet",
            ResourceType::Mapping => "Mapping",
            ResourceType::Logical => "StructureDefinition",
        }
    }
}

/// Package - Exported FHIR resources
///
/// This represents resources that have been fully exported to FHIR JSON format.
/// These are the highest priority in fishing lookups.
#[derive(Debug, Default)]
pub struct Package {
    /// Exported resources indexed by canonical URL
    resources: HashMap<String, Arc<JsonValue>>,
    // Multiple versions can share a name. Prefer the latest local insertion.
    definitions: HashMap<String, Vec<String>>,
}

impl Package {
    /// Create a new empty package
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an exported resource to the package
    pub fn add_resource(&mut self, canonical_url: String, resource: JsonValue) {
        if let Some(previous) = self.resources.get(&canonical_url)
            && let Some(name) = previous.get("name").and_then(JsonValue::as_str)
            && let Some(urls) = self.definitions.get_mut(name)
        {
            urls.retain(|url| url != &canonical_url);
        }
        if resource.get("resourceType").and_then(JsonValue::as_str) == Some("StructureDefinition")
            && let Some(name) = resource.get("name").and_then(JsonValue::as_str)
        {
            self.definitions
                .entry(name.to_owned())
                .or_default()
                .push(canonical_url.clone());
        }
        self.resources.insert(canonical_url, Arc::new(resource));
    }

    pub(crate) fn definition_by_name(&self, name: &str) -> Option<Arc<JsonValue>> {
        self.fish(self.definitions.get(name)?.last()?)
    }

    /// Fish for a resource in the package
    pub fn fish(&self, identifier: &str) -> Option<Arc<JsonValue>> {
        self.resources.get(identifier).cloned()
    }

    /// Get all resources in the package (for iteration)
    pub fn all_resources(&self) -> &HashMap<String, Arc<JsonValue>> {
        &self.resources
    }
}

/// Fishing Context - Coordinates all three tiers of resource resolution
///
/// Implements the SUSHI fishing pattern:
/// 1. Check Package (exported resources)
/// 2. Check Tank (FSH definitions) - returns None if found!
/// 3. Check Canonical (external FHIR packages)
pub struct FishingContext {
    /// Canonical facade for external FHIR package resolution
    canonical_session: Arc<DefinitionSession>,
    /// Tank containing parsed FSH resources
    tank: Arc<RwLock<FshTank>>,
    /// Package containing exported FHIR resources
    package: Arc<RwLock<Package>>,
    /// Alias table for resolving FSH aliases to canonical URLs
    alias_table: Option<Arc<crate::semantic::AliasTable>>,
}

/// Shared helper to build FishableMetadata with a specific canonical base
fn extract_metadata_with_base(resource: &FhirResource, canonical_base: &str) -> FishableMetadata {
    // Determine the FHIR resource type string
    let resource_type = match resource.resource_type {
        ResourceType::Profile | ResourceType::Extension | ResourceType::Logical => {
            "StructureDefinition".to_string()
        }
        ResourceType::ValueSet => "ValueSet".to_string(),
        ResourceType::CodeSystem => "CodeSystem".to_string(),
        ResourceType::Instance => "Instance".to_string(),
        ResourceType::Invariant => "Invariant".to_string(),
        ResourceType::RuleSet => "RuleSet".to_string(),
        ResourceType::Mapping => "Mapping".to_string(),
    };

    // Determine the StructureDefinition type if applicable
    let sd_type = match resource.resource_type {
        ResourceType::Profile => Some("Profile".to_string()),
        ResourceType::Extension => Some("Extension".to_string()),
        ResourceType::Logical => Some("Logical".to_string()),
        _ => None,
    };

    // Construct canonical URL from configured base
    let url = format!("{}/{}/{}", canonical_base, resource_type, resource.id);

    FishableMetadata {
        id: resource.id.clone(),
        name: resource.name.clone().unwrap_or_else(|| resource.id.clone()),
        url,
        resource_type,
        sd_type,
        parent: resource.parent.clone(),
        instance_usage: None,
    }
}

impl FishingContext {
    /// Create a new fishing context
    pub fn new(
        canonical_session: Arc<DefinitionSession>,
        tank: Arc<RwLock<FshTank>>,
        package: Arc<RwLock<Package>>,
    ) -> Self {
        Self {
            canonical_session,
            tank,
            package,
            alias_table: None,
        }
    }

    /// Set the alias table for resolving FSH aliases
    pub fn with_alias_table(mut self, alias_table: Arc<crate::semantic::AliasTable>) -> Self {
        self.alias_table = Some(alias_table);
        self
    }

    /// Public helper to extract metadata without needing a tank/context instance (used in tests)
    pub fn extract_metadata(resource: &FhirResource) -> FishableMetadata {
        extract_metadata_with_base(resource, "http://example.org/fhir")
    }

    /// Resolve an alias to its canonical URL
    ///
    /// Returns the canonical URL if the name is an alias, otherwise returns None.
    pub fn resolve_alias(&self, name: &str) -> Option<String> {
        self.alias_table
            .as_ref()
            .and_then(|table| table.resolve(name).map(|s| s.to_string()))
    }

    /// Fish for a FHIR resource following the three-tier priority
    ///
    /// # Arguments
    ///
    /// * `identifier` - Resource ID, canonical URL, or name
    /// * `resource_types` - Filter by resource types (empty = any type)
    ///
    /// # Returns
    ///
    /// * `Ok(Some(resource))` - Found in package or canonical
    /// * `Ok(None)` - Found in tank (blocking external lookup) OR not found anywhere
    /// * `Err(...)` - Error during canonical resolution
    pub async fn fish(
        &self,
        identifier: &str,
        resource_types: &[ResourceType],
    ) -> CanonicalResult<Option<Arc<JsonValue>>> {
        trace!("Fishing for {} (types: {:?})", identifier, resource_types);

        // Tier 1: Check package (already exported)
        if let Some(resource) = self.fish_in_package(identifier).await? {
            debug!("Found {} in package", identifier);
            return Ok(Some(resource));
        }

        // Tier 2: Check tank (FSH definitions)
        // If found here, return None to block external lookup
        if self.is_in_tank(identifier, resource_types).await {
            debug!("Found {} in tank - blocking external lookup", identifier);
            return Ok(None);
        }

        // Tier 3: Check canonical (external FHIR packages)
        self.fish_in_canonical(identifier).await
    }

    /// Fish for a StructureDefinition specifically
    pub async fn fish_structure_definition(
        &self,
        identifier: &str,
    ) -> CanonicalResult<Option<StructureDefinition>> {
        trace!("Fishing for StructureDefinition: {}", identifier);

        // Resolve alias first
        let identifier = self
            .resolve_alias(identifier)
            .unwrap_or_else(|| identifier.to_string());

        // Helper to generate name variants
        let name_candidates = vec![
            identifier.clone(),
            identifier.to_ascii_lowercase(),
            camel_to_kebab(&identifier),
        ];

        // Helper to skip unexpected Extension hits (SUSHI behavior for non-extension parents)
        let is_unexpected_extension =
            |sd: &StructureDefinition| sd.type_field == "Extension" && identifier != "Extension";

        // Check package first
        if let Some(json) = self.fish_in_package(identifier.as_str()).await?
            && let Ok(sd) = serde_json::from_value((*json).clone())
        {
            return Ok(Some(sd));
        }

        // Check tank
        let resource_types = vec![
            ResourceType::Profile,
            ResourceType::Extension,
            ResourceType::Logical,
        ];
        if self.is_in_tank(identifier.as_str(), &resource_types).await {
            debug!(
                "Found StructureDefinition {} in tank - blocking external lookup",
                identifier
            );
            return Ok(None);
        }

        // Fast path: Use find_profile_parent for case-insensitive search with Extension exclusion
        // This is optimized to search by id/name/url with proper package priority ordering
        // Skip this for Extension lookups (they should match Extensions)
        for cand in &name_candidates {
            if cand == "Extension" {
                continue;
            }

            if let Ok(Some(resource)) = self.canonical_session.find_profile_parent(cand).await
                && let Ok(sd) =
                    serde_json::from_value::<StructureDefinition>((*resource.content).clone())
            {
                debug!("Found StructureDefinition {} via find_profile_parent", cand);
                return Ok(Some(sd));
            }
        }

        // Try canonical by URL for each candidate
        for cand in &name_candidates {
            match self
                .canonical_session
                .resolve_structure_definition(cand)
                .await
            {
                Ok(Some(sd)) => {
                    if is_unexpected_extension(&sd) {
                        debug!(
                            "StructureDefinition {} resolved to Extension ({}), continuing search",
                            cand, sd.url
                        );
                        continue;
                    }
                    debug!("Found StructureDefinition {} in canonical by URL", cand);
                    return Ok(Some(sd));
                }
                Ok(None) => {}
                Err(e) => {
                    debug!("Error resolving StructureDefinition {} by URL: {}", cand, e);
                }
            }
        }

        // Name-based lookups (with suffix variants) for each candidate
        for cand in &name_candidates {
            // Direct name
            if let Ok(Some(resource)) = self
                .canonical_session
                .resource_by_type_and_name("StructureDefinition", cand)
                .await
                && let Ok(sd) = serde_json::from_value((*resource.content).clone())
            {
                if is_unexpected_extension(&sd) {
                    debug!(
                        "StructureDefinition {} resolved to Extension ({}), continuing search",
                        cand, sd.url
                    );
                } else {
                    debug!("Found StructureDefinition {} in canonical by name", cand);
                    return Ok(Some(sd));
                }
            }

            // ID-based lookup (some packages use id separate from name)
            if let Ok(Some(resource)) = self
                .canonical_session
                .resource_by_type_and_id("StructureDefinition", cand)
                .await
                && let Ok(sd) = serde_json::from_value((*resource.content).clone())
            {
                if is_unexpected_extension(&sd) {
                    debug!(
                        "StructureDefinition {} (id) resolved to Extension ({}), continuing search",
                        cand, sd.url
                    );
                } else {
                    debug!("Found StructureDefinition {} in canonical by id", cand);
                    return Ok(Some(sd));
                }
            }

            // With Profile suffix
            if !cand.ends_with("Profile") {
                let with_suffix = format!("{}Profile", cand);
                if let Ok(Some(resource)) = self
                    .canonical_session
                    .resource_by_type_and_name("StructureDefinition", &with_suffix)
                    .await
                    && let Ok(sd) = serde_json::from_value((*resource.content).clone())
                {
                    if is_unexpected_extension(&sd) {
                        debug!(
                            "StructureDefinition {} (suffix) resolved to Extension ({}), continuing search",
                            with_suffix, sd.url
                        );
                    } else {
                        debug!(
                            "Found StructureDefinition {} in canonical by name with Profile suffix as {}",
                            cand, with_suffix
                        );
                        return Ok(Some(sd));
                    }
                }
            }

            // Without Profile suffix
            if cand.ends_with("Profile") {
                let without_suffix = &cand[..cand.len() - 7];
                if let Ok(Some(resource)) = self
                    .canonical_session
                    .resource_by_type_and_name("StructureDefinition", without_suffix)
                    .await
                    && let Ok(sd) = serde_json::from_value((*resource.content).clone())
                {
                    if is_unexpected_extension(&sd) {
                        debug!(
                            "StructureDefinition {} (no suffix) resolved to Extension ({}), continuing search",
                            without_suffix, sd.url
                        );
                    } else {
                        debug!(
                            "Found StructureDefinition {} in canonical by name without Profile suffix as {}",
                            cand, without_suffix
                        );
                        return Ok(Some(sd));
                    }
                }
            }
        }

        debug!("StructureDefinition {} not found in canonical", identifier);
        Ok(None)
    }

    /// Fish for an Extension StructureDefinition by id/name
    ///
    /// Unlike `fish_structure_definition`, this method specifically looks for Extensions
    /// and does NOT skip them. Use this when resolving extension URLs.
    pub async fn fish_extension(
        &self,
        identifier: &str,
    ) -> CanonicalResult<Option<StructureDefinition>> {
        trace!("Fishing for Extension: {}", identifier);

        // Resolve alias first
        let identifier = self
            .resolve_alias(identifier)
            .unwrap_or_else(|| identifier.to_string());

        // Generate name variants
        let name_candidates = vec![
            identifier.clone(),
            identifier.to_ascii_lowercase(),
            camel_to_kebab(&identifier),
        ];

        // Check package first
        if let Some(json) = self.fish_in_package(identifier.as_str()).await?
            && let Ok(sd) = serde_json::from_value::<StructureDefinition>((*json).clone())
            && sd.type_field == "Extension"
        {
            return Ok(Some(sd));
        }

        // Check tank for Extension type
        if self
            .is_in_tank(identifier.as_str(), &[ResourceType::Extension])
            .await
            && let Some(metadata) = self
                .fish_metadata(&identifier, &[ResourceType::Extension])
                .await
            && !metadata.url.is_empty()
        {
            // Build a minimal StructureDefinition with the URL
            // We only need url for extension resolution
            let sd = StructureDefinition::new(
                metadata.url,
                metadata.name,
                "Extension".to_string(),
                StructureDefinitionKind::ComplexType,
            );
            debug!("Found Extension {} in tank", identifier);
            return Ok(Some(sd));
        }

        // Try canonical lookups - this time we WANT Extensions
        for cand in &name_candidates {
            // Try by URL
            if let Ok(Some(sd)) = self
                .canonical_session
                .resolve_structure_definition(cand)
                .await
                && sd.type_field == "Extension"
            {
                debug!("Found Extension {} in canonical by URL", cand);
                return Ok(Some(sd));
            }

            // Try by name
            if let Ok(Some(resource)) = self
                .canonical_session
                .resource_by_type_and_name("StructureDefinition", cand)
                .await
                && let Ok(sd) =
                    serde_json::from_value::<StructureDefinition>((*resource.content).clone())
                && sd.type_field == "Extension"
            {
                debug!("Found Extension {} in canonical by name", cand);
                return Ok(Some(sd));
            }

            // Try by id
            if let Ok(Some(resource)) = self
                .canonical_session
                .resource_by_type_and_id("StructureDefinition", cand)
                .await
                && let Ok(sd) =
                    serde_json::from_value::<StructureDefinition>((*resource.content).clone())
                && sd.type_field == "Extension"
            {
                debug!("Found Extension {} in canonical by id", cand);
                return Ok(Some(sd));
            }
        }

        debug!("Extension {} not found", identifier);
        Ok(None)
    }

    /// Check if a resource is in the package
    async fn fish_in_package(&self, identifier: &str) -> CanonicalResult<Option<Arc<JsonValue>>> {
        let package = self.package.read().await;
        Ok(package.fish(identifier))
    }

    /// Check if a resource is in the tank
    async fn is_in_tank(&self, identifier: &str, resource_types: &[ResourceType]) -> bool {
        let tank = self.tank.read().await;
        tank.contains(identifier, resource_types)
    }

    /// Fish in canonical (external FHIR packages)
    async fn fish_in_canonical(&self, identifier: &str) -> CanonicalResult<Option<Arc<JsonValue>>> {
        let result = self.canonical_session.resolve(identifier).await;

        match result {
            Ok(resource) => {
                debug!("Found {} in canonical", identifier);
                Ok(Some(Arc::new((*resource.content).clone())))
            }
            Err(_) => {
                // Not found in canonical
                Ok(None)
            }
        }
    }

    /// Get access to the tank (for adding resources during parsing)
    pub fn tank(&self) -> Arc<RwLock<FshTank>> {
        Arc::clone(&self.tank)
    }

    /// Get access to the package (for adding exported resources)
    pub fn package(&self) -> Arc<RwLock<Package>> {
        Arc::clone(&self.package)
    }

    /// Get access to the canonical session
    pub fn canonical_session(&self) -> Arc<DefinitionSession> {
        Arc::clone(&self.canonical_session)
    }

    /// Extract lightweight metadata from a tank resource without full export
    ///
    /// This is much faster than full FHIR export and is sufficient for dependency
    /// resolution and quick lookups. Returns None if the resource is not found.
    ///
    /// # Arguments
    ///
    /// * `identifier` - Resource ID, canonical URL, or name
    /// * `resource_types` - Optional filter by resource types
    ///
    /// # Returns
    ///
    /// * `Some(metadata)` - Found resource with lightweight metadata
    /// * `None` - Resource not found in tank
    pub async fn fish_metadata(
        &self,
        identifier: &str,
        resource_types: &[ResourceType],
    ) -> Option<FishableMetadata> {
        let tank = self.tank.read().await;

        // Try to find the resource in the tank
        let resource = tank.fish(identifier, resource_types)?;

        // Extract lightweight metadata using tank's canonical base
        Some(tank.extract_metadata(resource))
    }

    /// Resolve an InstanceOf value to its base FHIR resourceType
    ///
    /// For instances, we need to know the actual FHIR resourceType (Patient, Observation, etc.)
    /// to properly prefix references. The InstanceOf value can be:
    /// - A base FHIR type (e.g., "Patient") - return as-is
    /// - A profile name (e.g., "USCorePractitioner") - resolve via fishing to get the base type
    ///
    /// # Arguments
    ///
    /// * `instance_of` - The InstanceOf value from an Instance definition
    ///
    /// # Returns
    ///
    /// * `Some(base_type)` - The resolved FHIR resourceType (e.g., "Patient", "Practitioner")
    /// * `None` - Could not resolve the type
    pub async fn resolve_instance_base_type(&self, instance_of: &str) -> Option<String> {
        // Check if it's already a base FHIR resourceType
        if is_base_fhir_resource_type(instance_of) {
            return Some(instance_of.to_string());
        }

        // Try to resolve as a profile via fishing
        if let Ok(Some(sd)) = self.fish_structure_definition(instance_of).await {
            // The type_field contains the base FHIR resourceType
            // e.g., for USCorePractitioner profile, type_field = "Practitioner"
            if !sd.type_field.is_empty() {
                return Some(sd.type_field);
            }
        }

        // Check tank for local profile definitions
        let tank = self.tank.read().await;
        if let Some(resource) = tank.fish(instance_of, &[ResourceType::Profile]) {
            // For local profiles, the parent field contains the base type
            if let Some(parent) = resource.parent.clone() {
                // Release the lock before recursive call
                drop(tank);
                // Recursively resolve if the parent is also a profile
                return Box::pin(self.resolve_instance_base_type(&parent)).await;
            }
        }

        debug!(
            "Could not resolve base type for InstanceOf: {}",
            instance_of
        );
        None
    }
}

/// Check if a name is a base FHIR resourceType
fn is_base_fhir_resource_type(name: &str) -> bool {
    matches!(
        name,
        "Account"
            | "ActivityDefinition"
            | "AdministrableProductDefinition"
            | "AdverseEvent"
            | "AllergyIntolerance"
            | "Appointment"
            | "AppointmentResponse"
            | "AuditEvent"
            | "Basic"
            | "Binary"
            | "BiologicallyDerivedProduct"
            | "BodyStructure"
            | "Bundle"
            | "CapabilityStatement"
            | "CarePlan"
            | "CareTeam"
            | "CatalogEntry"
            | "ChargeItem"
            | "ChargeItemDefinition"
            | "Citation"
            | "Claim"
            | "ClaimResponse"
            | "ClinicalImpression"
            | "ClinicalUseDefinition"
            | "CodeSystem"
            | "Communication"
            | "CommunicationRequest"
            | "CompartmentDefinition"
            | "Composition"
            | "ConceptMap"
            | "Condition"
            | "Consent"
            | "Contract"
            | "Coverage"
            | "CoverageEligibilityRequest"
            | "CoverageEligibilityResponse"
            | "DetectedIssue"
            | "Device"
            | "DeviceDefinition"
            | "DeviceMetric"
            | "DeviceRequest"
            | "DeviceUseStatement"
            | "DiagnosticReport"
            | "DocumentManifest"
            | "DocumentReference"
            | "Encounter"
            | "Endpoint"
            | "EnrollmentRequest"
            | "EnrollmentResponse"
            | "EpisodeOfCare"
            | "EventDefinition"
            | "Evidence"
            | "EvidenceReport"
            | "EvidenceVariable"
            | "ExampleScenario"
            | "ExplanationOfBenefit"
            | "FamilyMemberHistory"
            | "Flag"
            | "Goal"
            | "GraphDefinition"
            | "Group"
            | "GuidanceResponse"
            | "HealthcareService"
            | "ImagingStudy"
            | "Immunization"
            | "ImmunizationEvaluation"
            | "ImmunizationRecommendation"
            | "ImplementationGuide"
            | "Ingredient"
            | "InsurancePlan"
            | "Invoice"
            | "Library"
            | "Linkage"
            | "List"
            | "Location"
            | "ManufacturedItemDefinition"
            | "Measure"
            | "MeasureReport"
            | "Media"
            | "Medication"
            | "MedicationAdministration"
            | "MedicationDispense"
            | "MedicationKnowledge"
            | "MedicationRequest"
            | "MedicationStatement"
            | "MedicinalProductDefinition"
            | "MessageDefinition"
            | "MessageHeader"
            | "MolecularSequence"
            | "NamingSystem"
            | "NutritionOrder"
            | "NutritionProduct"
            | "Observation"
            | "ObservationDefinition"
            | "OperationDefinition"
            | "OperationOutcome"
            | "Organization"
            | "OrganizationAffiliation"
            | "PackagedProductDefinition"
            | "Parameters"
            | "Patient"
            | "PaymentNotice"
            | "PaymentReconciliation"
            | "Person"
            | "PlanDefinition"
            | "Practitioner"
            | "PractitionerRole"
            | "Procedure"
            | "Provenance"
            | "Questionnaire"
            | "QuestionnaireResponse"
            | "RegulatedAuthorization"
            | "RelatedPerson"
            | "RequestGroup"
            | "ResearchDefinition"
            | "ResearchElementDefinition"
            | "ResearchStudy"
            | "ResearchSubject"
            | "RiskAssessment"
            | "Schedule"
            | "SearchParameter"
            | "ServiceRequest"
            | "Slot"
            | "Specimen"
            | "SpecimenDefinition"
            | "StructureDefinition"
            | "StructureMap"
            | "Subscription"
            | "SubscriptionStatus"
            | "SubscriptionTopic"
            | "Substance"
            | "SubstanceDefinition"
            | "SupplyDelivery"
            | "SupplyRequest"
            | "Task"
            | "TerminologyCapabilities"
            | "TestReport"
            | "TestScript"
            | "ValueSet"
            | "VerificationResult"
            | "VisionPrescription"
    )
}

/// Convert CamelCase to kebab-case (simple heuristic)
fn camel_to_kebab(s: &str) -> String {
    let mut result = String::new();
    let mut prev_was_lower = false;

    for (i, ch) in s.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 && prev_was_lower {
                result.push('-');
            }
            result.push(ch.to_ascii_lowercase());
            prev_was_lower = false;
        } else {
            result.push(ch);
            prev_was_lower = ch.is_lowercase();
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Location;

    #[test]
    fn local_definition_index_tracks_replacements() {
        let mut package = Package::new();
        let sd = serde_json::json!({"name":"Foo","resourceType":"StructureDefinition"});
        package.add_resource("a".into(), sd.clone());
        package.add_resource("b".into(), sd);
        package.add_resource(
            "b".into(),
            serde_json::json!({"name":"Foo","resourceType":"ValueSet"}),
        );
        assert_eq!(package.definition_by_name("Foo"), package.fish("a"));
        package.add_resource(
            "a".into(),
            serde_json::json!({"name":"Bar","resourceType":"StructureDefinition"}),
        );
        assert!(package.definition_by_name("Foo").is_none());
        assert_eq!(package.definition_by_name("Bar"), package.fish("a"));
    }

    fn create_test_resource(id: &str, name: &str, resource_type: ResourceType) -> FhirResource {
        FhirResource {
            resource_type,
            id: id.to_string(),
            name: Some(name.to_string()),
            title: None,
            description: None,
            parent: None,
            elements: Vec::new(),
            location: Location::default(),
            metadata: crate::semantic::ResourceMetadata::default(),
        }
    }

    #[test]
    fn test_tank_add_and_lookup() {
        let mut tank = FshTank::new();
        let resource =
            create_test_resource("patient-profile", "PatientProfile", ResourceType::Profile);

        tank.add_resource(resource);

        // Lookup by ID
        assert!(tank.contains("patient-profile", &[]));
        assert!(tank.fish("patient-profile", &[]).is_some());

        // Lookup by name
        assert!(tank.contains("PatientProfile", &[]));
        assert!(tank.fish("PatientProfile", &[]).is_some());

        // Lookup by URL
        assert!(tank.contains(
            "http://example.org/fhir/StructureDefinition/patient-profile",
            &[]
        ));
    }

    #[test]
    fn test_tank_type_filtering() {
        let mut tank = FshTank::new();
        tank.add_resource(create_test_resource(
            "patient-profile",
            "PatientProfile",
            ResourceType::Profile,
        ));
        tank.add_resource(create_test_resource(
            "patient-vs",
            "PatientVS",
            ResourceType::ValueSet,
        ));

        // Should find with matching type
        assert!(tank.contains("patient-profile", &[ResourceType::Profile]));
        assert!(!tank.contains("patient-profile", &[ResourceType::ValueSet]));

        // Should find with empty type filter
        assert!(tank.contains("patient-profile", &[]));
    }

    #[test]
    fn test_package_add_and_lookup() {
        let mut package = Package::new();
        let resource = serde_json::json!({
            "resourceType": "StructureDefinition",
            "id": "patient-profile",
            "name": "PatientProfile"
        });

        package.add_resource(
            "http://example.org/fhir/StructureDefinition/patient-profile".to_string(),
            resource,
        );

        let found = package.fish("http://example.org/fhir/StructureDefinition/patient-profile");
        assert!(found.is_some());
        assert_eq!(found.unwrap()["id"], "patient-profile");
    }

    #[test]
    fn test_fishing_priority_package_first() {
        let tank = Arc::new(RwLock::new(FshTank::new()));
        let package = Arc::new(RwLock::new(Package::new()));

        block_on(async {
            {
                let mut pkg = package.write().await;
                pkg.add_resource(
                    "http://example.org/test".to_string(),
                    serde_json::json!({"source": "package"}),
                );
            }
            {
                let mut t = tank.write().await;
                t.add_resource(create_test_resource("test", "Test", ResourceType::Profile));
            }

            let pkg = package.read().await;
            let result = pkg.fish("http://example.org/test");
            assert!(result.is_some());
            assert_eq!(result.unwrap()["source"], "package");
        });
    }

    #[test]
    fn test_fishing_tank_blocks_external() {
        let tank = Arc::new(RwLock::new(FshTank::new()));

        block_on(async {
            {
                let mut t = tank.write().await;
                t.add_resource(create_test_resource("test", "Test", ResourceType::Profile));
            }

            let t = tank.read().await;
            let result = t.fish("test", &[ResourceType::Profile]);
            assert!(result.is_some());
            assert!(t.contains("test", &[ResourceType::Profile]));
        });
    }

    // ===== Metadata Extraction Tests =====

    #[test]
    fn test_extract_metadata_profile() {
        let resource =
            create_test_resource("patient-profile", "PatientProfile", ResourceType::Profile);
        let metadata = FishingContext::extract_metadata(&resource);

        assert_eq!(metadata.id, "patient-profile");
        assert_eq!(metadata.name, "PatientProfile");
        assert_eq!(metadata.resource_type, "StructureDefinition");
        assert_eq!(metadata.sd_type, Some("Profile".to_string()));
        assert_eq!(metadata.parent, None);
        assert!(metadata.url.contains("patient-profile"));
    }

    #[test]
    fn test_extract_metadata_extension() {
        let mut resource =
            create_test_resource("my-extension", "MyExtension", ResourceType::Extension);
        resource.parent = Some("Extension".to_string());

        let metadata = FishingContext::extract_metadata(&resource);

        assert_eq!(metadata.id, "my-extension");
        assert_eq!(metadata.name, "MyExtension");
        assert_eq!(metadata.resource_type, "StructureDefinition");
        assert_eq!(metadata.sd_type, Some("Extension".to_string()));
        assert_eq!(metadata.parent, Some("Extension".to_string()));
    }

    #[test]
    fn test_extract_metadata_valueset() {
        let resource =
            create_test_resource("diagnosis-codes", "DiagnosisCodes", ResourceType::ValueSet);
        let metadata = FishingContext::extract_metadata(&resource);

        assert_eq!(metadata.id, "diagnosis-codes");
        assert_eq!(metadata.name, "DiagnosisCodes");
        assert_eq!(metadata.resource_type, "ValueSet");
        assert_eq!(metadata.sd_type, None);
        assert_eq!(metadata.parent, None);
    }

    #[test]
    fn test_extract_metadata_codesystem() {
        let resource = create_test_resource("color-codes", "ColorCodes", ResourceType::CodeSystem);
        let metadata = FishingContext::extract_metadata(&resource);

        assert_eq!(metadata.id, "color-codes");
        assert_eq!(metadata.name, "ColorCodes");
        assert_eq!(metadata.resource_type, "CodeSystem");
        assert_eq!(metadata.sd_type, None);
    }

    #[test]
    fn test_extract_metadata_logical() {
        let resource = create_test_resource("my-logical", "MyLogical", ResourceType::Logical);
        let metadata = FishingContext::extract_metadata(&resource);

        assert_eq!(metadata.id, "my-logical");
        assert_eq!(metadata.name, "MyLogical");
        assert_eq!(metadata.resource_type, "StructureDefinition");
        assert_eq!(metadata.sd_type, Some("Logical".to_string()));
    }

    #[test]
    fn test_fish_metadata_by_id() {
        let tank = Arc::new(RwLock::new(FshTank::new()));
        let package = Arc::new(RwLock::new(Package::new()));
        let session = Arc::new(DefinitionSession::for_testing());

        block_on(async {
            {
                let mut t = tank.write().await;
                let mut resource = create_test_resource(
                    "patient-profile",
                    "PatientProfile",
                    ResourceType::Profile,
                );
                resource.parent = Some("Patient".to_string());
                t.add_resource(resource);
            }

            let ctx = FishingContext::new(session, tank, package);
            let metadata = ctx.fish_metadata("patient-profile", &[]).await;
            assert!(metadata.is_some());

            let metadata = metadata.unwrap();
            assert_eq!(metadata.id, "patient-profile");
            assert_eq!(metadata.name, "PatientProfile");
            assert_eq!(metadata.parent, Some("Patient".to_string()));
        });
    }

    #[test]
    fn test_fish_metadata_by_name() {
        let tank = Arc::new(RwLock::new(FshTank::new()));
        let package = Arc::new(RwLock::new(Package::new()));
        let session = Arc::new(DefinitionSession::for_testing());

        block_on(async {
            {
                let mut t = tank.write().await;
                t.add_resource(create_test_resource(
                    "patient-profile",
                    "PatientProfile",
                    ResourceType::Profile,
                ));
            }

            let ctx = FishingContext::new(session, tank, package);
            let metadata = ctx.fish_metadata("PatientProfile", &[]).await;
            assert!(metadata.is_some());

            let metadata = metadata.unwrap();
            assert_eq!(metadata.id, "patient-profile");
            assert_eq!(metadata.name, "PatientProfile");
        });
    }

    #[test]
    fn test_fish_metadata_with_type_filter() {
        let tank = Arc::new(RwLock::new(FshTank::new()));
        let package = Arc::new(RwLock::new(Package::new()));
        let session = Arc::new(DefinitionSession::for_testing());

        block_on(async {
            {
                let mut t = tank.write().await;
                t.add_resource(create_test_resource(
                    "patient-profile",
                    "PatientProfile",
                    ResourceType::Profile,
                ));
                t.add_resource(create_test_resource(
                    "patient-vs",
                    "PatientVS",
                    ResourceType::ValueSet,
                ));
            }

            let ctx = FishingContext::new(session, tank, package);

            let metadata = ctx
                .fish_metadata("patient-profile", &[ResourceType::Profile])
                .await;
            assert!(metadata.is_some());
            assert_eq!(metadata.unwrap().sd_type, Some("Profile".to_string()));

            let metadata = ctx
                .fish_metadata("patient-profile", &[ResourceType::ValueSet])
                .await;
            assert!(metadata.is_none());

            let metadata = ctx
                .fish_metadata("patient-vs", &[ResourceType::ValueSet])
                .await;
            assert!(metadata.is_some());
            assert_eq!(metadata.unwrap().resource_type, "ValueSet");
        });
    }

    #[test]
    fn test_fish_metadata_not_found() {
        let tank = Arc::new(RwLock::new(FshTank::new()));
        let package = Arc::new(RwLock::new(Package::new()));
        let session = Arc::new(DefinitionSession::for_testing());

        block_on(async {
            let ctx = FishingContext::new(session, tank, package);
            let metadata = ctx.fish_metadata("nonexistent", &[]).await;
            assert!(metadata.is_none());
        });
    }

    #[test]
    fn test_fish_metadata_url_format() {
        let tank = Arc::new(RwLock::new(FshTank::new()));
        let package = Arc::new(RwLock::new(Package::new()));
        let session = Arc::new(DefinitionSession::for_testing());

        block_on(async {
            {
                let mut t = tank.write().await;
                t.add_resource(create_test_resource(
                    "patient-profile",
                    "PatientProfile",
                    ResourceType::Profile,
                ));
                t.add_resource(create_test_resource(
                    "my-vs",
                    "MyVS",
                    ResourceType::ValueSet,
                ));
            }

            let ctx = FishingContext::new(session, tank, package);
            let metadata = ctx.fish_metadata("patient-profile", &[]).await.unwrap();
            assert_eq!(
                metadata.url,
                "http://example.org/fhir/StructureDefinition/patient-profile"
            );

            let metadata = ctx.fish_metadata("my-vs", &[]).await.unwrap();
            assert_eq!(metadata.url, "http://example.org/fhir/ValueSet/my-vs");
        });
    }
}
