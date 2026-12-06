//! `ee model status` / `ee model list` reporting (EE-294).
//!
//! Surfaces the state of the workspace's local embedding/model registry in a
//! stable, machine-readable shape. Frankensearch owns model manifests and
//! loading; an explicit fetch selects a registered local model for the workspace.
//! Status and list expose availability and degraded-mode posture without
//! requiring agents to scrape `ee index status`.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::workspace_fingerprint;
use crate::core::degraded_aggregation::{DegradationAggregationInput, aggregate_degraded_entries};
use crate::core::index::{
    EMBEDDING_DOWNLOAD_TIMEOUT, EmbeddingPosture, IndexHealth, IndexStatusOptions,
    IndexStatusReport, active_embedding_registry_input_with_source, current_embedding_posture,
    default_embedder_model_root, get_index_status_in_current_snapshot,
    get_index_status_with_connection, load_model2vec_model, model2vec_model_destination_dir,
    model2vec_model_dir_verification, model2vec_model_name, selected_embedding_registry_model_id,
    verified_default_local_model_available_for_workspace,
};
// Test-only: constructed by the inline `#[cfg(test)]` suites below.
#[cfg(test)]
use crate::core::index::{POTION_MODEL_NAME, potion_model_destination_dir};
use crate::db::{
    CreateEmbeddingMetadataInput, CreateModelRegistryInput, DbConnection, DbError,
    ModelRegistryUpsertOutcome, StoredModelRegistryEntry,
};
use crate::models::DomainError;
use crate::models::EMBEDDING_POSTURE_MODE_NEURAL_REMOTE;
use crate::models::model_registry::{
    EmbedBackend, EmbeddingMetadataRecord, EmbeddingPooling, ModelDistanceMetric, ModelProvider,
    ModelPurpose, ModelRegistryStatus, SemanticModelAdmissibilityBudget,
};
use frankensearch::Model2VecEmbedder;
use frankensearch::embed::{
    ConsentSource, DownloadConsent, ModelDownloader, ModelLifecycle, ModelManifest,
    RegisteredModel2Vec, is_verification_cached, verify_dir_and_record,
};

/// Convert a DbError to DomainError, preserving MigrationDrift as a distinct error code.
///
/// Bug: eidetic_engine_cli-wfgr
fn db_error_to_domain(error: DbError, context: &str, repair: Option<String>) -> DomainError {
    match error {
        DbError::MigrationDrift {
            version,
            expected_name,
            actual_name,
            expected_checksum,
            actual_checksum,
        } => DomainError::MigrationDrift {
            message: format!(
                "{context}: migration {version} drifted; expected {} ({}), found {actual_name} ({actual_checksum})",
                expected_name.as_deref().unwrap_or("<missing>"),
                expected_checksum.as_deref().unwrap_or("<missing>"),
            ),
            repair: Some("Reinstall ee or restore database from backup".to_string()),
        },
        other => DomainError::Storage {
            message: format!("{context}: {other}"),
            repair,
        },
    }
}

pub use crate::models::{MODEL_LIST_SCHEMA_V1, MODEL_STATUS_SCHEMA_V2};

const DEFAULT_DB_FILE: &str = "ee.db";
const RERANK_MODEL_MANIFEST_JSON: &str = include_str!("../data/rerank_model_manifest.json");
const DEFAULT_RERANK_MODEL_ALIAS: &str = "rerank-default";
const DEFAULT_RERANK_MODEL_ARTIFACT_NAME: &str = "rerank-default-v1.tar.zst";

pub const RERANK_MODEL_MANIFEST_SCHEMA_V1: &str = "ee.model_manifest.v1";
pub const MODEL_FETCH_SCHEMA_V2: &str = "ee.model_fetch.v2";
pub const MODEL_LIFECYCLE_SCHEMA_V1: &str = "ee.model_lifecycle.v1";

const MODEL_LIFECYCLE_REDACTION_STATUS: &str = "paths_workspace_relative_or_hashed_no_content";
const MODEL_LIFECYCLE_INDEX_ID: &str = "search-main";
const MODEL_LIFECYCLE_INDEX_METADATA_FILE: &str = "meta.json";
const MODEL_LIFECYCLE_INDEX_METADATA_LIMIT: u64 = 4 * 1024 * 1024;
const HASH_FALLBACK_MODEL_ID: &str = "frankensearch-hash-fallback";
const DEFAULT_EMBEDDING_MODEL_ALIAS: &str = "embedding-default";

#[derive(Debug)]
struct VerifiedRerankArtifact {
    bytes: Vec<u8>,
    content_length_bytes: u64,
    hash_blake3: String,
    hash_sha256: String,
}

/// Options for `ee model status`.
#[derive(Clone, Debug)]
pub struct ModelStatusOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: Option<&'a Path>,
}

/// Options for `ee model list`.
#[derive(Clone, Debug)]
pub struct ModelListOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: Option<&'a Path>,
}

/// Options for `ee model fetch`.
#[derive(Clone, Debug)]
pub struct ModelFetchOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: Option<&'a Path>,
    pub model_id: &'a str,
    pub from_file: Option<&'a Path>,
    pub model_store_root: Option<&'a Path>,
}

/// Bundled local-first model manifest for the default reranker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RerankModelManifest {
    pub schema: String,
    pub model_id: String,
    pub hash_blake3: String,
    pub hash_sha256: String,
    pub content_length_bytes: u64,
    pub source_uri: String,
    pub fallback_source_uris: Vec<String>,
    pub license: String,
    pub license_uri: String,
    pub quantization: String,
    pub inference_dimensions: RerankModelInferenceDimensions,
    pub signed_attestation: RerankModelSignedAttestation,
}

impl RerankModelManifest {
    fn validate(&self) -> Result<(), String> {
        if self.schema != RERANK_MODEL_MANIFEST_SCHEMA_V1 {
            return Err(format!(
                "unexpected rerank model manifest schema `{}`",
                self.schema
            ));
        }
        if self.model_id.trim().is_empty() {
            return Err("rerank model manifest has an empty model_id".to_string());
        }
        if !is_hex_hash_64(&self.hash_blake3) {
            return Err("rerank model manifest hash_blake3 must be 64 hex characters".to_string());
        }
        if !is_hex_hash_64(&self.hash_sha256) {
            return Err("rerank model manifest hash_sha256 must be 64 hex characters".to_string());
        }
        if self.content_length_bytes == 0 {
            return Err("rerank model manifest content_length_bytes must be positive".to_string());
        }
        if !is_https_uri(&self.source_uri) {
            return Err("rerank model manifest source_uri must be HTTPS".to_string());
        }
        if self
            .fallback_source_uris
            .iter()
            .any(|source| !is_https_uri(source))
        {
            return Err("rerank model manifest fallback_source_uris must all be HTTPS".to_string());
        }
        if self.license.trim().is_empty() || !is_https_uri(&self.license_uri) {
            return Err(
                "rerank model manifest must include a license and HTTPS license_uri".to_string(),
            );
        }
        if self.quantization.trim().is_empty()
            || self.inference_dimensions.input_max_tokens == 0
            || self.inference_dimensions.output_dimension == 0
        {
            return Err("rerank model manifest inference dimensions are incomplete".to_string());
        }
        match self.signed_attestation.status.as_str() {
            "verified" => {
                let complete = self
                    .signed_attestation
                    .sigstore_bundle
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                    && self
                        .signed_attestation
                        .signer_identity
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                    && self
                        .signed_attestation
                        .signed_at
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty());
                if !complete {
                    return Err(
                        "verified rerank model attestation is missing provenance fields"
                            .to_string(),
                    );
                }
            }
            "unavailable" => {
                if self.signed_attestation.sigstore_bundle.is_some()
                    || self.signed_attestation.signer_identity.is_some()
                    || self.signed_attestation.signed_at.is_some()
                {
                    return Err(
                        "unavailable rerank model attestation must not claim provenance fields"
                            .to_string(),
                    );
                }
            }
            _ => {
                return Err(
                    "rerank model attestation status must be verified or unavailable".to_string(),
                );
            }
        }
        Ok(())
    }

    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": self.schema,
            "modelId": self.model_id,
            "hashBlake3": self.hash_blake3,
            "hashSha256": self.hash_sha256,
            "contentLengthBytes": self.content_length_bytes,
            "sourceUri": redact_model_source_uri(&self.source_uri),
            "fallbackSourceUris": self
                .fallback_source_uris
                .iter()
                .map(|source| redact_model_source_uri(source))
                .collect::<Vec<_>>(),
            "license": self.license,
            "licenseUri": self.license_uri,
            "quantization": self.quantization,
            "inferenceDimensions": {
                "inputMaxTokens": self.inference_dimensions.input_max_tokens,
                "outputDimension": self.inference_dimensions.output_dimension,
            },
            "signedAttestation": {
                "status": self.signed_attestation.status,
                "sigstoreBundle": self.signed_attestation.sigstore_bundle,
                "signerIdentity": self.signed_attestation.signer_identity,
                "signedAt": self.signed_attestation.signed_at,
            },
        })
    }
}

/// Inference shape declared by the rerank model manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RerankModelInferenceDimensions {
    pub input_max_tokens: u32,
    pub output_dimension: u32,
}

/// Sigstore provenance pointer declared by the rerank model manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RerankModelSignedAttestation {
    pub status: String,
    pub sigstore_bundle: Option<String>,
    pub signer_identity: Option<String>,
    pub signed_at: Option<String>,
}

/// Single registry entry shaped for public output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelRegistryEntryView {
    pub id: String,
    pub provider: String,
    pub model_name: String,
    pub purpose: String,
    pub status: String,
    pub dimension: Option<u32>,
    pub distance_metric: Option<String>,
    pub version: Option<String>,
    pub source_uri: Option<String>,
    pub content_hash: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub last_checked_at: Option<String>,
}

impl ModelRegistryEntryView {
    fn from_stored(entry: StoredModelRegistryEntry) -> Self {
        Self {
            id: entry.id,
            provider: entry.provider.as_str().to_string(),
            model_name: entry.model_name,
            purpose: entry.purpose.as_str().to_string(),
            status: entry.status.as_str().to_string(),
            dimension: entry.dimension,
            distance_metric: entry
                .distance_metric
                .map(|metric| metric.as_str().to_string()),
            version: entry.version,
            source_uri: entry.source_uri,
            content_hash: entry.content_hash,
            created_at: entry.created_at,
            updated_at: entry.updated_at,
            last_checked_at: entry.last_checked_at,
        }
    }

    fn data_json(&self) -> serde_json::Value {
        let source_uri = self.source_uri.as_deref().map(redact_model_source_uri);
        serde_json::json!({
            "id": self.id,
            "provider": self.provider,
            "modelName": self.model_name,
            "purpose": self.purpose,
            "status": self.status,
            "dimension": self.dimension,
            "distanceMetric": self.distance_metric,
            "version": self.version,
            "sourceUri": source_uri,
            "contentHash": self.content_hash,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
            "lastCheckedAt": self.last_checked_at,
        })
    }
}

/// Resolved active embedder shaped for public output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelStatusActive {
    pub posture: EmbeddingPosture,
    /// Which embedding backend is actually serving retrieval (GH #34).
    ///
    /// Derived from the posture rather than from process-global state so
    /// `ee model status` describes the workspace it was pointed at.
    pub backend: EmbedBackend,
    pub fast_model_id: String,
    pub fast_dimension: usize,
    pub quality_model_id: Option<String>,
    pub quality_dimension: Option<usize>,
    pub semantic: bool,
    pub deterministic: bool,
    pub source: String,
    pub selected_registry_entry: Option<ModelRegistryEntryView>,
}

/// Map an embedding posture onto the small backend vocabulary.
///
/// A remote embedder is semantic too, so the remote mode has to be tested
/// before the semantic flag or a remote endpoint would report as `neural_local`.
fn backend_for_posture(posture: &EmbeddingPosture) -> EmbedBackend {
    if posture.mode == EMBEDDING_POSTURE_MODE_NEURAL_REMOTE {
        EmbedBackend::RemoteApi
    } else if posture.semantic {
        EmbedBackend::NeuralLocal
    } else {
        EmbedBackend::HashFallback
    }
}

impl ModelStatusActive {
    fn from_embedding_posture(
        posture: EmbeddingPosture,
        selected_registry_entry: Option<ModelRegistryEntryView>,
    ) -> Self {
        Self {
            backend: backend_for_posture(&posture),
            fast_model_id: posture.fast_model_id.clone(),
            fast_dimension: posture.fast_dimension,
            quality_model_id: posture.quality_model_id.clone(),
            quality_dimension: posture.quality_dimension,
            semantic: posture.semantic,
            deterministic: posture.deterministic,
            source: posture.source.clone(),
            selected_registry_entry,
            posture,
        }
    }

    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "posture": self.posture.data_json(),
            "backend": self.backend.as_str(),
            "fastModelId": self.fast_model_id,
            "fastDimension": self.fast_dimension,
            "qualityModelId": self.quality_model_id,
            "qualityDimension": self.quality_dimension,
            "semantic": self.semantic,
            "deterministic": self.deterministic,
            "source": self.source,
            "selectedRegistryEntry": self
                .selected_registry_entry
                .as_ref()
                .map(ModelRegistryEntryView::data_json),
        })
    }
}

/// Local reranker registry posture shaped for public output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelStatusReranker {
    pub registered_count: usize,
    pub available_count: usize,
    pub available_model_ids: Vec<String>,
    pub selected_registry_entry: Option<ModelRegistryEntryView>,
    pub manifest: RerankModelManifest,
    pub fetch_command: String,
}

impl ModelStatusReranker {
    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "registeredCount": self.registered_count,
            "availableCount": self.available_count,
            "availableModelIds": self.available_model_ids,
            "selectedRegistryEntry": self
                .selected_registry_entry
                .as_ref()
                .map(ModelRegistryEntryView::data_json),
            "manifest": self.manifest.data_json(),
            "fetchCommand": self.fetch_command,
        })
    }
}

/// Stable degradation marker for model status / list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: &'static str,
    pub repair: Option<&'static str>,
    pub resolution: Option<&'static str>,
}

const AUTOMATIC_REPAIR_UNAVAILABLE: &str = "automatic_repair_unavailable";

const DEG_NO_REGISTRY_ENTRIES: ModelDegradation = ModelDegradation {
    code: "model_registry_empty",
    severity: "low",
    message: "No models are registered for this workspace; running on deterministic hash fallback.",
    repair: Some("ee index reembed --workspace ."),
    resolution: None,
};

const DEG_NO_AVAILABLE_MODEL: ModelDegradation = ModelDegradation {
    code: "model_registry_no_available_entry",
    severity: "medium",
    message: "Model registry has entries but no embedding model is marked available; semantic search is degraded.",
    repair: Some("ee doctor --json"),
    resolution: None,
};

const DEG_RERANK_MODEL_MISSING: ModelDegradation = ModelDegradation {
    code: "rerank_model_missing",
    severity: "warning",
    message: "A reranker is registered but no default rerank model artifact is marked available; this build cannot repair the gap automatically.",
    repair: None,
    resolution: Some(AUTOMATIC_REPAIR_UNAVAILABLE),
};

const DEG_RERANK_MODEL_CORRUPT: ModelDegradation = ModelDegradation {
    code: "rerank_model_corrupt",
    severity: "high",
    message: "The registered default rerank model hash does not match the bundled manifest; this build cannot select or fetch a replacement artifact automatically.",
    repair: None,
    resolution: Some(AUTOMATIC_REPAIR_UNAVAILABLE),
};

const DEG_SEMANTIC_DIMENSION_EXCEEDS_BUDGET: ModelDegradation = ModelDegradation {
    code: "semantic_dimension_exceeds_budget",
    severity: "medium",
    message: "Available embedding model dimension exceeds the supported local budget; semantic search is degraded.",
    repair: Some("select a smaller local embedding model or run `ee index reembed --workspace .`"),
    resolution: None,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleReport {
    pub generated_at: String,
    pub workspace_fingerprint: String,
    pub semantic_readiness: ModelLifecycleSemanticReadiness,
    pub models: Vec<ModelLifecycleModelRow>,
    pub indexes: Vec<ModelLifecycleIndexRow>,
    pub degraded: Vec<ModelLifecycleDegradation>,
}

impl ModelLifecycleReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": MODEL_LIFECYCLE_SCHEMA_V1,
            "generatedAt": self.generated_at,
            "workspaceFingerprint": self.workspace_fingerprint,
            "redactionStatus": MODEL_LIFECYCLE_REDACTION_STATUS,
            "semanticReadiness": self.semantic_readiness.data_json(),
            "models": self
                .models
                .iter()
                .map(ModelLifecycleModelRow::data_json)
                .collect::<Vec<_>>(),
            "indexes": self
                .indexes
                .iter()
                .map(ModelLifecycleIndexRow::data_json)
                .collect::<Vec<_>>(),
            "degraded": lifecycle_degraded_data_json(&self.degraded),
        })
    }

    #[must_use]
    pub fn semantic_surface_degradation(
        &self,
        surface: &'static str,
    ) -> Option<ModelLifecycleDegradation> {
        self.semantic_readiness
            .semantic_surface_degradation(surface)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleSemanticReadiness {
    pub state: &'static str,
    pub mode: &'static str,
    pub selected_model_id: Option<String>,
    pub selected_index_id: Option<String>,
    pub dimension_compatibility: ModelLifecycleDimensionCompatibility,
    pub degraded: Vec<ModelLifecycleDegradation>,
}

impl ModelLifecycleSemanticReadiness {
    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "state": self.state,
            "mode": self.mode,
            "selectedModelId": self.selected_model_id,
            "selectedIndexId": self.selected_index_id,
            "dimensionCompatibility": self.dimension_compatibility.data_json(),
            "degraded": lifecycle_degraded_data_json(&self.degraded),
        })
    }

    #[must_use]
    pub fn semantic_surface_degradation(
        &self,
        surface: &'static str,
    ) -> Option<ModelLifecycleDegradation> {
        if self.state == "available" && self.mode == "semantic" {
            return None;
        }

        let primary = self.degraded.first();
        let repair = self
            .dimension_compatibility
            .repair
            .clone()
            .or_else(|| primary.and_then(|degradation| degradation.repair.clone()))
            .or_else(|| Some("ee index reembed --workspace .".to_string()));
        let reason = self
            .dimension_compatibility
            .mismatch_reason
            .clone()
            .or_else(|| primary.map(|degradation| degradation.message.clone()))
            .unwrap_or_else(|| {
                format!(
                    "semantic readiness state `{}` is not available in mode `{}`",
                    self.state, self.mode
                )
            });

        if self.dimension_compatibility.rule == "not_probed" {
            // GH#32: a failed probe is not evidence of an unavailable model.
            // Say so, and point at the standalone probe instead of a rebuild
            // loop that cannot change the outcome.
            return Some(ModelLifecycleDegradation {
                code: "model_lifecycle_unknown",
                severity: "warning",
                message: format!(
                    "Model lifecycle could not probe {surface} semantic readiness: {reason}. Semantic readiness is unknown (not probed), not unavailable; the active embedding backend still served this request."
                ),
                repair: Some(MODEL_LIFECYCLE_NOT_PROBED_REPAIR.to_string()),
            });
        }

        if self.dimension_compatibility.compatible == Some(false)
            || self.state == "dimension_mismatch"
        {
            return Some(ModelLifecycleDegradation {
                code: "embed_model_unavailable",
                severity: "high",
                message: format!(
                    "Model lifecycle reports {surface} semantic quality is dimension-incompatible: {reason}. Explicit memories remain available through lexical or anchored retrieval."
                ),
                repair,
            });
        }

        if let Some(index_degradation) = self.degraded.iter().find(|degradation| {
            matches!(
                degradation.code,
                "index_stale" | "index_missing" | "index_corrupt"
            )
        }) {
            return Some(ModelLifecycleDegradation {
                code: index_degradation.code,
                severity: index_degradation.severity,
                message: format!(
                    "Model lifecycle reports {surface} semantic quality is stale or unavailable: {} Results remain available through lexical or anchored retrieval when those indexes are usable.",
                    index_degradation.message
                ),
                repair: index_degradation.repair.clone().or(repair),
            });
        }

        Some(ModelLifecycleDegradation {
            code: "embed_model_unavailable",
            severity: primary.map_or("warning", |degradation| degradation.severity),
            message: format!(
                "Model lifecycle reports {surface} semantic quality is lexical-only: {reason}. Explicit memories remain available through lexical or anchored retrieval."
            ),
            repair,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleModelRow {
    pub model_id: String,
    pub provider: String,
    pub purpose: String,
    pub registry_status: String,
    pub state: &'static str,
    pub asset_provenance: ModelLifecycleAssetProvenance,
    pub embedding_metadata: Option<serde_json::Value>,
    pub dimension_compatibility: ModelLifecycleDimensionCompatibility,
    pub degraded: Vec<ModelLifecycleDegradation>,
}

impl ModelLifecycleModelRow {
    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "modelId": self.model_id,
            "provider": self.provider,
            "purpose": self.purpose,
            "registryStatus": self.registry_status,
            "state": self.state,
            "assetProvenance": self.asset_provenance.data_json(),
            "embeddingMetadata": self.embedding_metadata,
            "dimensionCompatibility": self.dimension_compatibility.data_json(),
            "degraded": lifecycle_degraded_data_json(&self.degraded),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleIndexRow {
    pub index_id: String,
    pub kind: &'static str,
    pub state: &'static str,
    pub stored_model_id: Option<String>,
    pub stored_model_revision: Option<String>,
    pub stored_model_hash: Option<String>,
    pub stored_dimension: Option<u32>,
    pub stored_distance_metric: Option<String>,
    pub stored_vector_dtype: Option<String>,
    pub last_rebuild_at: Option<String>,
    pub derived_from: Vec<String>,
    pub dimension_compatibility: ModelLifecycleDimensionCompatibility,
    pub degraded: Vec<ModelLifecycleDegradation>,
}

impl ModelLifecycleIndexRow {
    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "indexId": self.index_id,
            "kind": self.kind,
            "state": self.state,
            "storedModelId": self.stored_model_id,
            "storedModelRevision": self.stored_model_revision,
            "storedModelHash": self.stored_model_hash,
            "storedDimension": self.stored_dimension,
            "storedDistanceMetric": self.stored_distance_metric,
            "storedVectorDtype": self.stored_vector_dtype,
            "lastRebuildAt": self.last_rebuild_at,
            "derivedFrom": self.derived_from,
            "dimensionCompatibility": self.dimension_compatibility.data_json(),
            "degraded": lifecycle_degraded_data_json(&self.degraded),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleAssetProvenance {
    pub source_kind: &'static str,
    pub source_uri: Option<String>,
    pub registry_entry_id: Option<String>,
    pub model_revision: Option<String>,
    pub content_hash: Option<String>,
    pub asset_hash: Option<String>,
    pub manifest_hash: Option<String>,
    pub checked_at: Option<String>,
    pub provenance_complete: bool,
}

impl ModelLifecycleAssetProvenance {
    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "sourceKind": self.source_kind,
            "sourceUri": self.source_uri,
            "registryEntryId": self.registry_entry_id,
            "modelRevision": self.model_revision,
            "contentHash": self.content_hash,
            "assetHash": self.asset_hash,
            "manifestHash": self.manifest_hash,
            "checkedAt": self.checked_at,
            "provenanceComplete": self.provenance_complete,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleDimensionCompatibility {
    pub expected_dimension: Option<u32>,
    pub actual_dimension: Option<u32>,
    pub index_dimension: Option<u32>,
    pub distance_metric: Option<String>,
    pub vector_dtype: Option<String>,
    pub compatible: Option<bool>,
    pub rule: &'static str,
    pub mismatch_reason: Option<String>,
    pub repair: Option<String>,
}

impl ModelLifecycleDimensionCompatibility {
    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "expectedDimension": self.expected_dimension,
            "actualDimension": self.actual_dimension,
            "indexDimension": self.index_dimension,
            "distanceMetric": self.distance_metric,
            "vectorDtype": self.vector_dtype,
            "compatible": self.compatible,
            "rule": self.rule,
            "mismatchReason": self.mismatch_reason,
            "repair": self.repair,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelLifecycleDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
}

impl ModelLifecycleDegradation {
    fn new(
        code: &'static str,
        severity: &'static str,
        message: impl Into<String>,
        repair: Option<&'static str>,
    ) -> Self {
        Self {
            code,
            severity,
            message: message.into(),
            repair: repair.map(str::to_owned),
        }
    }

    fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "code": self.code,
            "severity": self.severity,
            "message": self.message,
            "repair": self.repair,
        })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ModelLifecycleIndexMetadata {
    stored_model_id: Option<String>,
    stored_model_revision: Option<String>,
    stored_model_hash: Option<String>,
    stored_dimension: Option<u32>,
    stored_distance_metric: Option<String>,
    stored_vector_dtype: Option<String>,
    derived_from: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ModelLifecycleAssetInspection {
    state: &'static str,
    content_hash: Option<String>,
    asset_hash: Option<String>,
    degraded: Vec<ModelLifecycleDegradation>,
    provenance_complete: bool,
}

/// Summary of download staging directories under the model cache root.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelStagingDirsReport {
    pub active_or_fresh_count: usize,
    pub abandoned_empty_count: usize,
    pub abandoned_non_empty_dead_pid_count: usize,
    pub reclaimable_count: usize,
    pub reclaimable_bytes: u64,
    pub repair: Option<&'static str>,
}

impl ModelStagingDirsReport {
    #[must_use]
    pub(crate) fn from_inventory(
        inventory: &crate::core::index_download_backoff::StagingDirInventory,
    ) -> Self {
        let repair =
            (inventory.reclaimable_count > 0).then_some("ee doctor --fix --workspace . --json");
        Self {
            active_or_fresh_count: inventory.active_or_fresh_count,
            abandoned_empty_count: inventory.abandoned_empty_count,
            abandoned_non_empty_dead_pid_count: inventory.abandoned_non_empty_dead_pid_count,
            reclaimable_count: inventory.reclaimable_count,
            reclaimable_bytes: inventory.reclaimable_bytes,
            repair,
        }
    }

    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "activeOrFreshCount": self.active_or_fresh_count,
            "abandonedEmptyCount": self.abandoned_empty_count,
            "abandonedNonEmptyDeadPidCount": self.abandoned_non_empty_dead_pid_count,
            "reclaimableCount": self.reclaimable_count,
            "reclaimableBytes": self.reclaimable_bytes,
            "repair": self.repair,
        })
    }
}

/// Report shape returned by `ee model status`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelStatusReport {
    pub schema: &'static str,
    pub workspace_path: PathBuf,
    pub database_path: PathBuf,
    pub active: ModelStatusActive,
    pub reranker: ModelStatusReranker,
    pub model_lifecycle: ModelLifecycleReport,
    pub staging_dirs: ModelStagingDirsReport,
    pub registered_count: usize,
    pub available_count: usize,
    pub degradations: Vec<ModelDegradation>,
}

impl ModelStatusReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": self.schema,
            "workspacePath": self.workspace_path.to_string_lossy(),
            "databasePath": self.database_path.to_string_lossy(),
            "active": self.active.data_json(),
            "reranker": self.reranker.data_json(),
            "modelLifecycle": self.model_lifecycle.data_json(),
            "stagingDirs": self.staging_dirs.data_json(),
            "registeredCount": self.registered_count,
            "availableCount": self.available_count,
            "degradations": model_degradations_data_json("model_status", &self.degradations),
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = String::new();
        output.push_str(&format!("Backend: {}\n", self.active.backend.as_str()));
        output.push_str(&format!(
            "Active embedder: {} (dim {}{}semantic={}, deterministic={})\n",
            self.active.fast_model_id,
            self.active.fast_dimension,
            self.active
                .quality_model_id
                .as_ref()
                .map_or_else(String::new, |id| format!(", quality {id} ")),
            self.active.semantic,
            self.active.deterministic,
        ));
        output.push_str(&format!("Source: {}\n", self.active.source));
        if let Some(selected) = &self.active.selected_registry_entry {
            output.push_str(&format!(
                "Selected registry model: {} ({}/{}, status {})\n",
                selected.id, selected.provider, selected.model_name, selected.status,
            ));
        }
        output.push_str(&format!(
            "Registered models: {} (available: {})\n",
            self.registered_count, self.available_count,
        ));
        output.push_str(&format!(
            "Rerankers: {} (available: {})\n",
            self.reranker.registered_count, self.reranker.available_count,
        ));
        if let Some(selected) = &self.reranker.selected_registry_entry {
            output.push_str(&format!(
                "Selected reranker: {} ({}/{}, status {})\n",
                selected.id, selected.provider, selected.model_name, selected.status,
            ));
        }
        if self.staging_dirs.reclaimable_count > 0 || self.staging_dirs.active_or_fresh_count > 0 {
            output.push_str(&format!(
                "Staging dirs: {} active/fresh, {} abandoned empty, {} abandoned dead-pid ({} reclaimable, {} bytes)\n",
                self.staging_dirs.active_or_fresh_count,
                self.staging_dirs.abandoned_empty_count,
                self.staging_dirs.abandoned_non_empty_dead_pid_count,
                self.staging_dirs.reclaimable_count,
                self.staging_dirs.reclaimable_bytes,
            ));
            if let Some(repair) = self.staging_dirs.repair {
                output.push_str(&format!("  repair: {repair}\n"));
            }
        }
        if !self.degradations.is_empty() {
            output.push_str("Degraded:\n");
            for degradation in &self.degradations {
                output.push_str(&format!(
                    "  [{}] {}",
                    degradation.severity, degradation.message,
                ));
                if let Some(repair) = degradation.repair {
                    output.push_str(&format!(" -> {repair}"));
                } else if let Some(resolution) = degradation.resolution {
                    output.push_str(&format!(" ({resolution})"));
                }
                output.push('\n');
            }
        }
        output
    }
}

/// Report shape returned by `ee model list`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelListReport {
    pub schema: &'static str,
    pub workspace_path: PathBuf,
    pub database_path: PathBuf,
    pub workspace_id: String,
    pub entries: Vec<ModelRegistryEntryView>,
    pub degradations: Vec<ModelDegradation>,
}

/// Report shape returned by `ee model fetch`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelFetchReport {
    pub schema: &'static str,
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub model_id: String,
    pub model_purpose: &'static str,
    pub source_path: PathBuf,
    pub stored_path: PathBuf,
    pub copied: bool,
    pub content_length_bytes: u64,
    pub hash_blake3: String,
    pub hash_sha256: String,
    pub registry_entry: Option<ModelRegistryEntryView>,
}

impl ModelFetchReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": self.schema,
            "workspacePath": self.workspace_path.to_string_lossy(),
            "databasePath": self.database_path.as_ref().map(|path| path.to_string_lossy()),
            "modelId": self.model_id,
            "modelPurpose": self.model_purpose,
            "sourcePath": redact_model_source_uri(&self.source_path.to_string_lossy()),
            "storedPath": redact_model_source_uri(&self.stored_path.to_string_lossy()),
            "copied": self.copied,
            "contentLengthBytes": self.content_length_bytes,
            "hashBlake3": self.hash_blake3,
            "hashSha256": self.hash_sha256,
            "registryEntry": self.registry_entry.as_ref().map(ModelRegistryEntryView::data_json),
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let registration = self.registry_entry.as_ref().map_or_else(
            || {
                "Model verified in the machine cache; no workspace registration requested."
                    .to_string()
            },
            |entry| format!("Registered model: {}", entry.id),
        );
        format!(
            "Fetched {} model {} ({} bytes, blake3:{})\n{}\n",
            self.model_purpose,
            self.model_id,
            self.content_length_bytes,
            self.hash_blake3,
            registration,
        )
    }
}

impl ModelListReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": self.schema,
            "workspacePath": self.workspace_path.to_string_lossy(),
            "databasePath": self.database_path.to_string_lossy(),
            "workspaceId": self.workspace_id,
            "entries": self
                .entries
                .iter()
                .map(ModelRegistryEntryView::data_json)
                .collect::<Vec<_>>(),
            "degradations": model_degradations_data_json("model_list", &self.degradations),
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = String::new();
        output.push_str(&format!(
            "Workspace: {} ({})\n",
            self.workspace_path.display(),
            self.workspace_id,
        ));
        if self.entries.is_empty() {
            output.push_str("No registered models.\n");
        } else {
            output.push_str(&format!("Models ({}):\n", self.entries.len()));
            for entry in &self.entries {
                output.push_str(&format!(
                    "  {}  {}/{}  purpose={}  status={}{}\n",
                    entry.id,
                    entry.provider,
                    entry.model_name,
                    entry.purpose,
                    entry.status,
                    entry
                        .dimension
                        .map_or_else(String::new, |dim| format!("  dim={dim}")),
                ));
            }
        }
        if !self.degradations.is_empty() {
            output.push_str("Degraded:\n");
            for degradation in &self.degradations {
                output.push_str(&format!(
                    "  [{}] {}",
                    degradation.severity, degradation.message,
                ));
                if let Some(repair) = degradation.repair {
                    output.push_str(&format!(" -> {repair}"));
                } else if let Some(resolution) = degradation.resolution {
                    output.push_str(&format!(" ({resolution})"));
                }
                output.push('\n');
            }
        }
        output
    }
}

fn model_degradations_data_json(
    source: &'static str,
    degradations: &[ModelDegradation],
) -> Vec<serde_json::Value> {
    aggregate_degraded_entries(degradations.iter().map(|entry| {
        DegradationAggregationInput::new(
            source,
            entry.code,
            entry.severity,
            entry.message,
            entry.repair.unwrap_or_default(),
        )
    }))
    .into_iter()
    .map(|entry| {
        let resolution = degradations
            .iter()
            .find(|degradation| {
                degradation.code == entry.code.as_str()
                    && degradation.message == entry.message.as_str()
            })
            .and_then(|degradation| degradation.resolution);
        let mut value = serde_json::json!({
            "code": entry.code,
            "severity": entry.severity,
            "message": entry.message,
            "repair": if entry.repair.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(entry.repair)
            },
            "sources": entry.sources,
        });
        if let Some(resolution) = resolution
            && let Some(object) = value.as_object_mut()
        {
            object.insert("resolution".to_owned(), serde_json::json!(resolution));
        }
        value
    })
    .collect()
}

fn lifecycle_degraded_data_json(
    degradations: &[ModelLifecycleDegradation],
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for degradation in degradations {
        if seen.insert(degradation.code) {
            out.push(degradation.data_json());
        }
    }
    out
}

#[cfg(test)]
std::thread_local! {
    static MODEL_LIFECYCLE_INDEX_STATUS_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn model_lifecycle_index_status_probes_for_test() -> u64 {
    MODEL_LIFECYCLE_INDEX_STATUS_PROBES.get()
}

/// `caller_holds_snapshot` must be true when `connection` belongs to a caller
/// that already owns the active read transaction (search, pack, and recall
/// run inside a pinned read snapshot). The standalone status probe opens its
/// own bounded read snapshot for evidence admission, which is a nested
/// `BEGIN` on such a connection; that probe fails, and GH#32 showed the
/// failure being silently turned into a fabricated "does not record a vector
/// dimension" verdict on every hybrid query.
fn build_model_lifecycle_report(
    workspace_path: &Path,
    database_path: &Path,
    connection: &DbConnection,
    caller_holds_snapshot: bool,
    entries: &[StoredModelRegistryEntry],
    selected_embedding_entry: Option<&StoredModelRegistryEntry>,
    cached_default_model_available: bool,
) -> ModelLifecycleReport {
    #[cfg(test)]
    MODEL_LIFECYCLE_INDEX_STATUS_PROBES
        .set(MODEL_LIFECYCLE_INDEX_STATUS_PROBES.get().saturating_add(1));
    let status_options = IndexStatusOptions {
        workspace_path: workspace_path.to_path_buf(),
        database_path: Some(database_path.to_path_buf()),
        index_dir: None,
    };
    let index_status = if caller_holds_snapshot {
        get_index_status_in_current_snapshot(&status_options, connection)
    } else {
        get_index_status_with_connection(&status_options, Some(connection))
    };
    build_model_lifecycle_report_with_index_status(
        workspace_path,
        database_path,
        entries,
        selected_embedding_entry,
        cached_default_model_available,
        index_status,
    )
}

fn build_model_lifecycle_report_with_index_status(
    workspace_path: &Path,
    database_path: &Path,
    entries: &[StoredModelRegistryEntry],
    selected_embedding_entry: Option<&StoredModelRegistryEntry>,
    cached_default_model_available: bool,
    index_status: Result<
        crate::core::index::IndexStatusReport,
        crate::core::index::IndexStatusError,
    >,
) -> ModelLifecycleReport {
    let generated_at = Utc::now().to_rfc3339();
    let fingerprint = workspace_fingerprint(workspace_path);
    // A failed probe yields no index evidence at all. Carry the real cause
    // forward so compatibility is reported as "not probed" rather than as
    // metadata that lacks a dimension (GH#32).
    let index_probe_error = index_status.as_ref().err().map(ToString::to_string);
    let mut index_metadata = index_status
        .as_ref()
        .ok()
        .and_then(|status| read_model_lifecycle_index_metadata(&status.index_dir).ok())
        .unwrap_or_default();
    // GH#19: indexes published before the metadata writer stamped the
    // embedder fingerprint carry a bare `meta.json` with no `storedDimension`,
    // which left semantic readiness permanently stuck at `unknown` even though
    // the fast vector tier on disk records both the dimension and the embedder
    // id that built it. Backfill the missing evidence from the FSVI header —
    // but only when the on-disk embedder id matches the selected registry
    // model, so a hash-fallback-built index can never masquerade as
    // semantic-compatible.
    if index_metadata.stored_dimension.is_none()
        && let Some(selected) = selected_embedding_entry
        && let Ok(status) = index_status.as_ref()
        && let Some((dimension, embedder_id)) =
            crate::core::index::read_fast_vector_index_fingerprint(&status.index_dir)
        && same_embedder_identity(&selected.model_name, &embedder_id)
    {
        index_metadata.stored_dimension = Some(dimension);
        if index_metadata.stored_model_id.is_none() {
            index_metadata.stored_model_id = Some(embedder_id);
        }
    }
    let mut index_degraded = index_status
        .as_ref()
        .map_or_else(index_status_error_degradation, |status| {
            index_health_degradations(status.health, status.last_check_error.as_deref())
        });
    if index_status.is_ok()
        && index_metadata == ModelLifecycleIndexMetadata::default()
        && selected_embedding_entry.is_some()
    {
        index_degraded.push(ModelLifecycleDegradation::new(
            "model_lifecycle_unknown",
            "warning",
            "Semantic index metadata did not record model dimension or hash evidence.",
            Some("ee index rebuild --workspace ."),
        ));
    }

    let selected_entry_id = selected_embedding_entry.map(|entry| entry.id.as_str());
    let mut models = entries
        .iter()
        .map(|entry| {
            model_lifecycle_row(
                entry,
                workspace_path,
                &generated_at,
                &index_metadata,
                index_probe_error.as_deref(),
                selected_entry_id == Some(entry.id.as_str()),
            )
        })
        .collect::<Vec<_>>();
    if selected_embedding_entry.is_none() {
        models.push(hash_fallback_lifecycle_row(&generated_at));
    }

    let index_row = model_lifecycle_index_row(
        workspace_path,
        database_path,
        index_status.as_ref().ok(),
        index_probe_error.as_deref(),
        &index_metadata,
        selected_embedding_entry,
        index_degraded,
    );
    let semantic_readiness = semantic_readiness_from_lifecycle(
        selected_embedding_entry,
        &models,
        &index_row,
        cached_default_model_available,
    );

    let mut degraded = semantic_readiness.degraded.clone();
    for model in &models {
        degraded.extend(model.degraded.clone());
    }
    degraded.extend(index_row.degraded.clone());
    if entries.is_empty() {
        degraded.push(ModelLifecycleDegradation::new(
            "model_registry_empty",
            "warning",
            "No available semantic model registry row was found.",
            Some("record or enable a local embedding model before semantic rebuild"),
        ));
    } else if selected_embedding_entry.is_none() {
        degraded.push(ModelLifecycleDegradation::new(
            "model_registry_no_available_entry",
            "warning",
            "Model registry has no available embedding model row.",
            Some("enable a local embedding model or repair the model registry"),
        ));
    }

    ModelLifecycleReport {
        generated_at,
        workspace_fingerprint: fingerprint,
        semantic_readiness,
        models,
        indexes: vec![index_row],
        degraded,
    }
}

fn model_lifecycle_row(
    entry: &StoredModelRegistryEntry,
    workspace_path: &Path,
    generated_at: &str,
    index_metadata: &ModelLifecycleIndexMetadata,
    index_probe_error: Option<&str>,
    selected: bool,
) -> ModelLifecycleModelRow {
    // GH#26: `metadata_json` is purpose-specific. Embedding rows carry an
    // `EmbeddingMetadataRecord`; reranker rows carry the
    // `ee.rerank_model_registry_metadata.v1` payload written by
    // `fetch_rerank_model` (no `dimension`, no embedding fields). Parsing every
    // row as embedding metadata misclassified valid reranker metadata as
    // `model_asset_corrupt`.
    let mut degraded = Vec::new();
    let (metadata, metadata_valid) = match entry.purpose {
        ModelPurpose::Embedding => match entry
            .metadata_json
            .as_deref()
            .map(EmbeddingMetadataRecord::from_json)
            .transpose()
        {
            Ok(metadata) => {
                let valid = metadata.is_some();
                (metadata, valid)
            }
            Err(error) => {
                degraded.push(ModelLifecycleDegradation::new(
                    "model_asset_corrupt",
                    "high",
                    format!(
                        "Embedding metadata for registry row {} is invalid: {error}",
                        entry.id
                    ),
                    Some("repair the model registry row so embedding metadata validates"),
                ));
                (None, false)
            }
        },
        ModelPurpose::Reranker => match entry
            .metadata_json
            .as_deref()
            .map(validate_rerank_registry_metadata)
            .transpose()
        {
            Ok(validated) => (None, validated.is_some()),
            Err(error) => {
                degraded.push(ModelLifecycleDegradation::new(
                    "model_asset_corrupt",
                    "high",
                    format!(
                        "Reranker metadata for registry row {} is invalid: {error}",
                        entry.id
                    ),
                    Some("ee model fetch rerank-default --workspace ."),
                ));
                (None, false)
            }
        },
        // No metadata schema is defined for these purposes yet; do not force
        // the embedding schema onto them, and do not claim complete
        // metadata-backed provenance either.
        ModelPurpose::Classifier | ModelPurpose::Other => (None, false),
    };
    let asset = inspect_model_lifecycle_asset(entry, workspace_path);
    degraded.extend(asset.degraded.clone());

    let dimension_compatibility = model_dimension_compatibility(
        entry,
        metadata.as_ref(),
        index_metadata,
        index_probe_error,
        selected,
    );
    if dimension_compatibility.compatible == Some(false) {
        degraded.push(ModelLifecycleDegradation::new(
            "model_dimension_mismatch",
            "high",
            dimension_compatibility
                .mismatch_reason
                .clone()
                .unwrap_or_else(|| "Model and index vector metadata do not match.".to_string()),
            Some("ee index reembed --workspace ."),
        ));
    }

    let state = model_lifecycle_state(entry, asset.state, &dimension_compatibility);
    let embedding_metadata = metadata
        .as_ref()
        .and_then(|metadata| serde_json::to_value(metadata).ok());

    ModelLifecycleModelRow {
        model_id: entry.id.clone(),
        provider: entry.provider.as_str().to_string(),
        purpose: entry.purpose.as_str().to_string(),
        registry_status: entry.status.as_str().to_string(),
        state,
        asset_provenance: ModelLifecycleAssetProvenance {
            source_kind: "model_registry",
            source_uri: entry
                .source_uri
                .as_deref()
                .map(|source| redact_lifecycle_source_uri(source, workspace_path)),
            registry_entry_id: Some(entry.id.clone()),
            model_revision: entry.version.clone(),
            content_hash: asset.content_hash,
            asset_hash: asset.asset_hash,
            manifest_hash: None,
            checked_at: entry
                .last_checked_at
                .clone()
                .or_else(|| Some(generated_at.to_string())),
            provenance_complete: asset.provenance_complete && metadata_valid,
        },
        embedding_metadata,
        dimension_compatibility,
        degraded,
    }
}

fn hash_fallback_lifecycle_row(generated_at: &str) -> ModelLifecycleModelRow {
    let degradation = ModelLifecycleDegradation::new(
        "lexical_fallback",
        "warning",
        "Hash fallback can keep lexical search honest but cannot prove semantic readiness.",
        None,
    );
    ModelLifecycleModelRow {
        model_id: HASH_FALLBACK_MODEL_ID.to_string(),
        provider: "hash".to_string(),
        purpose: "embedding".to_string(),
        registry_status: "unknown".to_string(),
        state: "lexical_fallback",
        asset_provenance: ModelLifecycleAssetProvenance {
            source_kind: "hash_fallback",
            source_uri: None,
            registry_entry_id: None,
            model_revision: None,
            content_hash: None,
            asset_hash: None,
            manifest_hash: None,
            checked_at: Some(generated_at.to_string()),
            provenance_complete: false,
        },
        embedding_metadata: None,
        dimension_compatibility: lexical_dimension_compatibility(
            Some("hash fallback is not a semantic model"),
            Some("enable a semantic embedding model before semantic indexing"),
        ),
        degraded: vec![degradation],
    }
}

fn inspect_model_lifecycle_asset(
    entry: &StoredModelRegistryEntry,
    workspace_path: &Path,
) -> ModelLifecycleAssetInspection {
    let mut degraded = Vec::new();
    let content_hash = match entry.content_hash.as_deref() {
        Some(hash) => match normalize_blake3_hash(hash) {
            Some(hash) => Some(hash),
            None => {
                degraded.push(ModelLifecycleDegradation::new(
                    "model_asset_corrupt",
                    "high",
                    format!(
                        "Registry row {} has an invalid content_hash shape; expected blake3:<64-hex>.",
                        entry.id
                    ),
                    Some("repair the model registry content_hash and re-check the model asset"),
                ));
                None
            }
        },
        None => None,
    };

    let Some(source_path) = entry
        .source_uri
        .as_deref()
        .and_then(|source| model_lifecycle_local_source_path(source, workspace_path))
    else {
        let corrupt = degraded
            .iter()
            .any(|degradation| degradation.code == "model_asset_corrupt");
        let provenance_complete = content_hash.is_some();
        return ModelLifecycleAssetInspection {
            state: if corrupt { "corrupt" } else { "available" },
            content_hash,
            asset_hash: None,
            degraded,
            provenance_complete,
        };
    };

    let metadata = match fs::symlink_metadata(&source_path) {
        Ok(metadata) => metadata,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            degraded.push(ModelLifecycleDegradation::new(
                "model_asset_missing",
                "high",
                format!("Model asset for registry row {} is missing.", entry.id),
                Some("fetch or rebuild the configured local model asset"),
            ));
            return ModelLifecycleAssetInspection {
                state: "missing",
                content_hash,
                asset_hash: None,
                degraded,
                provenance_complete: false,
            };
        }
        Err(error) => {
            degraded.push(ModelLifecycleDegradation::new(
                "model_asset_corrupt",
                "high",
                format!(
                    "Failed to inspect model asset for registry row {}: {error}",
                    entry.id
                ),
                Some("check permissions or repair the configured local model asset"),
            ));
            return ModelLifecycleAssetInspection {
                state: "corrupt",
                content_hash,
                asset_hash: None,
                degraded,
                provenance_complete: false,
            };
        }
    };

    // Model2Vec's canonical local asset is a verified *directory* of pinned
    // artifacts — the same directory `fetch_registered_embedding_model` writes
    // and the runtime loads — not one regular file. Judge it by the pinned
    // frankensearch manifest verification the runtime itself applies, so the
    // lifecycle observer can never call a model `model_asset_corrupt` while
    // search/pack are executing `neural_local` against it (GH#30).
    if metadata.file_type().is_dir() && is_model2vec_embedding_entry(entry) {
        return inspect_model2vec_lifecycle_dir(entry, &source_path, content_hash, degraded);
    }

    if !metadata.file_type().is_file() {
        degraded.push(ModelLifecycleDegradation::new(
            "model_asset_corrupt",
            "high",
            format!(
                "Model asset for registry row {} is not a regular file.",
                entry.id
            ),
            Some("replace the configured model asset with a regular file"),
        ));
        return ModelLifecycleAssetInspection {
            state: "corrupt",
            content_hash,
            asset_hash: None,
            degraded,
            provenance_complete: false,
        };
    }

    let asset_hash = hash_model_asset(&source_path);
    match (&content_hash, &asset_hash) {
        (Some(expected), Ok(actual)) if expected != actual => {
            degraded.push(ModelLifecycleDegradation::new(
                "model_asset_corrupt",
                "high",
                format!(
                    "Model asset hash for registry row {} does not match content_hash.",
                    entry.id
                ),
                Some("replace the model asset or update the registry after a trusted rebuild"),
            ));
            ModelLifecycleAssetInspection {
                state: "corrupt",
                content_hash,
                asset_hash: Some(actual.clone()),
                degraded,
                provenance_complete: false,
            }
        }
        (_, Ok(actual)) => ModelLifecycleAssetInspection {
            state: if degraded
                .iter()
                .any(|degradation| degradation.code == "model_asset_corrupt")
            {
                "corrupt"
            } else {
                "available"
            },
            provenance_complete: content_hash.is_some(),
            content_hash,
            asset_hash: Some(actual.clone()),
            degraded,
        },
        (_, Err(error)) => {
            degraded.push(ModelLifecycleDegradation::new(
                "model_asset_corrupt",
                "high",
                format!(
                    "Failed to hash model asset for registry row {}: {error}",
                    entry.id
                ),
                Some("check permissions or repair the configured local model asset"),
            ));
            ModelLifecycleAssetInspection {
                state: "corrupt",
                content_hash,
                asset_hash: None,
                degraded,
                provenance_complete: false,
            }
        }
    }
}

/// Whether a registry row is the Model2Vec embedding model whose local asset
/// is a directory of pinned artifacts rather than a single file.
fn is_model2vec_embedding_entry(entry: &StoredModelRegistryEntry) -> bool {
    entry.provider == ModelProvider::Model2Vec && entry.purpose == ModelPurpose::Embedding
}

/// Inspect a Model2Vec model directory with the same pinned-manifest check the
/// runtime uses before it will load the directory (`verify_dir_cached` against
/// the selected registration). Frankensearch owns the artifact set and per-file
/// digests; the lifecycle observer only reports whether that verification
/// passes, and does not invent a directory hash of its own (GH#30).
fn inspect_model2vec_lifecycle_dir(
    entry: &StoredModelRegistryEntry,
    source_path: &Path,
    content_hash: Option<String>,
    mut degraded: Vec<ModelLifecycleDegradation>,
) -> ModelLifecycleAssetInspection {
    let model_dir = fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
    let model = RegisteredModel2Vec::builtin(&entry.model_name).and_then(Result::ok);
    if !model
        .as_ref()
        .is_some_and(|model| model2vec_model_dir_verification(model, &model_dir).is_ok())
    {
        degraded.push(ModelLifecycleDegradation {
            code: "model_asset_corrupt",
            severity: "high",
            message: format!(
                "Model2Vec model directory for registry row {} failed pinned manifest verification.",
                entry.id
            ),
            repair: model.as_ref().map(|model| {
                format!(
                    "ee model fetch {} --workspace .",
                    embedding_model_fetch_name(model2vec_model_name(model))
                )
            }),
        });
        return ModelLifecycleAssetInspection {
            state: "corrupt",
            content_hash,
            asset_hash: None,
            degraded,
            provenance_complete: false,
        };
    }

    // The registry `content_hash` for this row is the runtime's embedder
    // fingerprint (see `active_embedder_content_hash`), not a digest of one
    // file, so there is no single asset hash to surface for a directory.
    let corrupt = degraded
        .iter()
        .any(|degradation| degradation.code == "model_asset_corrupt");
    ModelLifecycleAssetInspection {
        state: if corrupt { "corrupt" } else { "available" },
        provenance_complete: content_hash.is_some(),
        content_hash,
        asset_hash: None,
        degraded,
    }
}

/// Whether two embedder ids name the same model.
///
/// Tolerates the provider-prefixed spelling of an id
/// (`model2vec/potion-multilingual-128M` vs `potion-multilingual-128M`) and
/// ASCII case differences. The comparison still keys on the final path
/// segment, so a hash-fallback id can never match a semantic model id and a
/// fallback-built index cannot masquerade as semantic-compatible (GH#30).
fn same_embedder_identity(left: &str, right: &str) -> bool {
    fn last_segment(value: &str) -> String {
        value
            .trim()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    }
    let left = last_segment(left);
    !left.is_empty() && left == last_segment(right)
}

fn model_lifecycle_state(
    entry: &StoredModelRegistryEntry,
    asset_state: &'static str,
    dimension_compatibility: &ModelLifecycleDimensionCompatibility,
) -> &'static str {
    if asset_state == "missing" || asset_state == "corrupt" {
        return asset_state;
    }
    if dimension_compatibility.compatible == Some(false) {
        return "dimension_mismatch";
    }
    match entry.status {
        ModelRegistryStatus::Available => "available",
        ModelRegistryStatus::Unavailable => "cold",
        ModelRegistryStatus::Disabled => "unsupported_feature",
    }
}

fn model_dimension_compatibility(
    entry: &StoredModelRegistryEntry,
    metadata: Option<&EmbeddingMetadataRecord>,
    index_metadata: &ModelLifecycleIndexMetadata,
    index_probe_error: Option<&str>,
    selected: bool,
) -> ModelLifecycleDimensionCompatibility {
    if entry.purpose != ModelPurpose::Embedding {
        return ModelLifecycleDimensionCompatibility {
            expected_dimension: None,
            actual_dimension: entry.dimension,
            index_dimension: index_metadata.stored_dimension,
            distance_metric: entry
                .distance_metric
                .map(|metric| metric.as_str().to_string()),
            vector_dtype: metadata.map(|metadata| metadata.vector_dtype.as_str().to_string()),
            compatible: None,
            rule: "unsupported_feature",
            mismatch_reason: Some("model purpose is not embedding".to_string()),
            repair: None,
        };
    }

    let actual_dimension = metadata.map_or(entry.dimension, |metadata| Some(metadata.dimension));
    let distance_metric = metadata
        .map(|metadata| metadata.distance_metric.as_str().to_string())
        .or_else(|| {
            entry
                .distance_metric
                .map(|metric| metric.as_str().to_string())
        });
    let vector_dtype = metadata.map(|metadata| metadata.vector_dtype.as_str().to_string());
    let index_dimension = index_metadata.stored_dimension;

    if !selected || entry.status != ModelRegistryStatus::Available {
        return ModelLifecycleDimensionCompatibility {
            expected_dimension: actual_dimension,
            actual_dimension,
            index_dimension,
            distance_metric,
            vector_dtype,
            compatible: None,
            rule: "unknown",
            mismatch_reason: if selected {
                Some("model is not available for semantic readiness".to_string())
            } else {
                None
            },
            repair: None,
        };
    }

    if let Some(error) = index_probe_error {
        return not_probed_dimension_compatibility(
            actual_dimension,
            distance_metric,
            vector_dtype,
            error,
        );
    }

    if let (Some(actual), Some(index)) = (actual_dimension, index_dimension)
        && actual != index
    {
        return ModelLifecycleDimensionCompatibility {
            expected_dimension: Some(actual),
            actual_dimension,
            index_dimension,
            distance_metric: distance_metric.clone(),
            vector_dtype: vector_dtype.clone(),
            compatible: Some(false),
            rule: "exact_dimension_metric_dtype",
            mismatch_reason: Some(format!(
                "selected embedding dimension {actual} does not match index dimension {index}"
            )),
            repair: Some("ee index reembed --workspace .".to_string()),
        };
    }

    if let (Some(model_metric), Some(index_metric)) = (
        distance_metric.as_deref(),
        index_metadata.stored_distance_metric.as_deref(),
    ) && model_metric != index_metric
    {
        return ModelLifecycleDimensionCompatibility {
            expected_dimension: actual_dimension,
            actual_dimension,
            index_dimension,
            distance_metric: distance_metric.clone(),
            vector_dtype: vector_dtype.clone(),
            compatible: Some(false),
            rule: "exact_dimension_metric_dtype",
            mismatch_reason: Some(format!(
                "selected embedding metric {model_metric} does not match index metric {index_metric}"
            )),
            repair: Some("ee index reembed --workspace .".to_string()),
        };
    }

    if let (Some(model_dtype), Some(index_dtype)) = (
        vector_dtype.as_deref(),
        index_metadata.stored_vector_dtype.as_deref(),
    ) && model_dtype != index_dtype
    {
        return ModelLifecycleDimensionCompatibility {
            expected_dimension: actual_dimension,
            actual_dimension,
            index_dimension,
            distance_metric: distance_metric.clone(),
            vector_dtype: vector_dtype.clone(),
            compatible: Some(false),
            rule: "exact_dimension_metric_dtype",
            mismatch_reason: Some(format!(
                "selected embedding vector dtype {model_dtype} does not match index dtype {index_dtype}"
            )),
            repair: Some("ee index reembed --workspace .".to_string()),
        };
    }

    ModelLifecycleDimensionCompatibility {
        expected_dimension: actual_dimension,
        actual_dimension,
        index_dimension,
        distance_metric,
        vector_dtype,
        compatible: if actual_dimension.is_some() && index_dimension.is_some() {
            Some(true)
        } else {
            None
        },
        rule: if actual_dimension.is_some() && index_dimension.is_some() {
            "exact_dimension_metric_dtype"
        } else {
            "unknown"
        },
        mismatch_reason: if index_dimension.is_none() {
            Some("semantic index metadata does not record a vector dimension".to_string())
        } else {
            None
        },
        repair: if index_dimension.is_none() {
            Some("ee index rebuild --workspace .".to_string())
        } else {
            None
        },
    }
}

fn model_lifecycle_index_row(
    workspace_path: &Path,
    database_path: &Path,
    index_status: Option<&crate::core::index::IndexStatusReport>,
    index_probe_error: Option<&str>,
    metadata: &ModelLifecycleIndexMetadata,
    selected_embedding_entry: Option<&StoredModelRegistryEntry>,
    mut degraded: Vec<ModelLifecycleDegradation>,
) -> ModelLifecycleIndexRow {
    let selected_dimension = selected_embedding_entry.and_then(|entry| entry.dimension);
    let dimension_compatibility =
        index_dimension_compatibility(selected_embedding_entry, metadata, index_probe_error);
    if dimension_compatibility.compatible == Some(false) {
        degraded.push(ModelLifecycleDegradation::new(
            "model_dimension_mismatch",
            "high",
            dimension_compatibility
                .mismatch_reason
                .clone()
                .unwrap_or_else(|| {
                    "Index and selected model vector metadata do not match.".to_string()
                }),
            Some("ee index reembed --workspace ."),
        ));
    }

    let mut derived_from = metadata.derived_from.clone();
    if derived_from.is_empty() {
        derived_from.push(redact_lifecycle_path(database_path, workspace_path));
    }

    let state = if dimension_compatibility.compatible == Some(false) {
        "dimension_mismatch"
    } else {
        match index_status.map(|status| status.health) {
            Some(IndexHealth::Ready) if selected_embedding_entry.is_some() => "available",
            Some(IndexHealth::Ready) => "lexical_fallback",
            Some(IndexHealth::Stale) => "stale_index_model",
            Some(IndexHealth::Missing) => "missing",
            Some(IndexHealth::Corrupt) => "corrupt",
            None => "unknown",
        }
    };
    let kind = if metadata.stored_dimension.is_some() || selected_dimension.is_some() {
        "semantic"
    } else {
        "lexical"
    };

    ModelLifecycleIndexRow {
        index_id: MODEL_LIFECYCLE_INDEX_ID.to_string(),
        kind,
        state,
        stored_model_id: metadata.stored_model_id.clone(),
        stored_model_revision: metadata.stored_model_revision.clone(),
        stored_model_hash: metadata.stored_model_hash.clone(),
        stored_dimension: metadata.stored_dimension,
        stored_distance_metric: metadata.stored_distance_metric.clone(),
        stored_vector_dtype: metadata.stored_vector_dtype.clone(),
        last_rebuild_at: index_status.and_then(|status| status.last_rebuild_at.clone()),
        derived_from,
        dimension_compatibility,
        degraded,
    }
}

/// Compatibility verdict when the index-status probe itself failed: no index
/// evidence was read, so the answer is "not probed", never "incompatible" or
/// "metadata lacks a dimension" (GH#32).
fn not_probed_dimension_compatibility(
    actual_dimension: Option<u32>,
    distance_metric: Option<String>,
    vector_dtype: Option<String>,
    error: &str,
) -> ModelLifecycleDimensionCompatibility {
    ModelLifecycleDimensionCompatibility {
        expected_dimension: actual_dimension,
        actual_dimension,
        index_dimension: None,
        distance_metric,
        vector_dtype,
        compatible: None,
        rule: "not_probed",
        mismatch_reason: Some(format!(
            "semantic index status could not be probed: {}",
            bounded_probe_error(error)
        )),
        repair: Some(MODEL_LIFECYCLE_NOT_PROBED_REPAIR.to_string()),
    }
}

const MODEL_LIFECYCLE_NOT_PROBED_REPAIR: &str = "ee model status --workspace . --json";

/// `mismatchReason` is schema-bounded to 256 bytes; keep room for the prefix.
const MODEL_LIFECYCLE_PROBE_ERROR_MAX_BYTES: usize = 160;

fn bounded_probe_error(error: &str) -> String {
    let error = error.trim();
    if error.len() <= MODEL_LIFECYCLE_PROBE_ERROR_MAX_BYTES {
        return error.to_string();
    }
    let mut end = MODEL_LIFECYCLE_PROBE_ERROR_MAX_BYTES;
    while end > 0 && !error.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &error[..end])
}

fn index_dimension_compatibility(
    selected_embedding_entry: Option<&StoredModelRegistryEntry>,
    metadata: &ModelLifecycleIndexMetadata,
    index_probe_error: Option<&str>,
) -> ModelLifecycleDimensionCompatibility {
    let Some(entry) = selected_embedding_entry else {
        return lexical_dimension_compatibility(
            Some("lexical index has no semantic vector dimension"),
            None,
        );
    };
    let actual_dimension = entry.dimension;
    let index_dimension = metadata.stored_dimension;
    let distance_metric = entry
        .distance_metric
        .map(|metric| metric.as_str().to_string())
        .or_else(|| metadata.stored_distance_metric.clone());
    let vector_dtype = metadata.stored_vector_dtype.clone();
    if let Some(error) = index_probe_error {
        return not_probed_dimension_compatibility(
            actual_dimension,
            distance_metric,
            vector_dtype,
            error,
        );
    }
    if let (Some(actual), Some(index)) = (actual_dimension, index_dimension)
        && actual != index
    {
        return ModelLifecycleDimensionCompatibility {
            expected_dimension: actual_dimension,
            actual_dimension,
            index_dimension,
            distance_metric,
            vector_dtype,
            compatible: Some(false),
            rule: "exact_dimension_metric_dtype",
            mismatch_reason: Some(format!(
                "selected embedding dimension {actual} does not match index dimension {index}"
            )),
            repair: Some("ee index reembed --workspace .".to_string()),
        };
    }
    ModelLifecycleDimensionCompatibility {
        expected_dimension: actual_dimension,
        actual_dimension,
        index_dimension,
        distance_metric,
        vector_dtype,
        compatible: if actual_dimension.is_some() && index_dimension.is_some() {
            Some(true)
        } else {
            None
        },
        rule: if actual_dimension.is_some() && index_dimension.is_some() {
            "exact_dimension_metric_dtype"
        } else {
            "unknown"
        },
        mismatch_reason: if index_dimension.is_none() {
            Some("semantic index metadata does not record a vector dimension".to_string())
        } else {
            None
        },
        repair: if index_dimension.is_none() {
            Some("ee index rebuild --workspace .".to_string())
        } else {
            None
        },
    }
}

/// Whether a verified machine-level model cache can actually serve semantic
/// retrieval for this index, i.e. the index is not missing, corrupt, stale for
/// its model, or of a proven-incompatible dimension.
///
/// Deliberately narrow. When this is false the caller falls through to the
/// ESTABLISHED lexical answer rather than composing a new one: a broken index
/// with an available model is a pre-existing reporting question of its own, and
/// changing its degradation code here would silently rewrite a contract that
/// `lifecycle_surface_degradation_reports_lexical_only_readiness` pins. This
/// bead is only about the case where retrieval really is serving semantically
/// (bd-xivcz).
fn cached_default_model_can_serve(index_row: &ModelLifecycleIndexRow) -> bool {
    !matches!(index_row.state, "missing" | "corrupt" | "stale_index_model")
        && index_row.dimension_compatibility.compatible != Some(false)
}

/// Readiness for the state the embedder resolver actually serves: no AVAILABLE
/// registry row, but a verified machine-level model cache and a usable index.
fn cached_default_model_readiness(
    index_row: &ModelLifecycleIndexRow,
) -> ModelLifecycleSemanticReadiness {
    ModelLifecycleSemanticReadiness {
        state: "available",
        mode: "semantic",
        selected_model_id: Some(BUNDLED_EMBEDDING_MODEL_ID.to_owned()),
        selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
        dimension_compatibility: index_row.dimension_compatibility.clone(),
        degraded: Vec::new(),
    }
}

fn semantic_readiness_from_lifecycle(
    selected_embedding_entry: Option<&StoredModelRegistryEntry>,
    models: &[ModelLifecycleModelRow],
    index_row: &ModelLifecycleIndexRow,
    cached_default_model_available: bool,
) -> ModelLifecycleSemanticReadiness {
    let Some(selected) = selected_embedding_entry else {
        // No AVAILABLE registry row is not the same as no semantic model. The
        // bundled row is registered `Unavailable` on purpose so it cannot shadow
        // a verified machine-level cache, and the embedder resolver falls through
        // to that cache and serves real neural vectors from it. Reading the
        // registry alone made this surface report "no available semantic
        // embedding model" for workspaces whose searches were demonstrably
        // hybrid, and that answer then propagated into `ee search`'s
        // `embed_model_unavailable`, the `ee.embedding_posture.v1` fields and
        // `ee doctor` — handing users a repair for a model that was working
        // (bd-xivcz).
        if cached_default_model_available && cached_default_model_can_serve(index_row) {
            return cached_default_model_readiness(index_row);
        }
        let degraded = vec![ModelLifecycleDegradation::new(
            "lexical_fallback",
            "warning",
            "Semantic retrieval is unavailable; lexical retrieval remains available.",
            Some("install or enable a local Frankensearch embedding model"),
        )];
        return ModelLifecycleSemanticReadiness {
            state: "lexical_fallback",
            mode: "lexical_fallback",
            selected_model_id: None,
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: lexical_dimension_compatibility(
                Some("no available semantic embedding model"),
                Some(
                    "install or enable a local Frankensearch embedding model, then rebuild the semantic index",
                ),
            ),
            degraded,
        };
    };

    let Some(selected_model) = models.iter().find(|model| model.model_id == selected.id) else {
        return ModelLifecycleSemanticReadiness {
            state: "unknown",
            mode: "unknown",
            selected_model_id: Some(selected.id.clone()),
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: index_row.dimension_compatibility.clone(),
            degraded: vec![ModelLifecycleDegradation::new(
                "model_lifecycle_unknown",
                "high",
                "Selected embedding registry row was not present in lifecycle model rows.",
                Some("ee doctor --json"),
            )],
        };
    };
    if matches!(
        selected_model.state,
        "missing" | "corrupt" | "dimension_mismatch"
    ) {
        return ModelLifecycleSemanticReadiness {
            state: selected_model.state,
            mode: "blocked",
            selected_model_id: Some(selected.id.clone()),
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: selected_model.dimension_compatibility.clone(),
            degraded: selected_model.degraded.clone(),
        };
    }
    if index_row.state == "dimension_mismatch" {
        return ModelLifecycleSemanticReadiness {
            state: "dimension_mismatch",
            mode: "blocked",
            selected_model_id: Some(selected.id.clone()),
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: index_row.dimension_compatibility.clone(),
            degraded: index_row.degraded.clone(),
        };
    }
    if matches!(index_row.state, "missing" | "corrupt" | "stale_index_model") {
        let degraded = index_row.degraded.clone();
        return ModelLifecycleSemanticReadiness {
            state: "lexical_fallback",
            mode: "lexical_fallback",
            selected_model_id: Some(selected.id.clone()),
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: index_row.dimension_compatibility.clone(),
            degraded,
        };
    }
    if index_row.dimension_compatibility.rule == "not_probed" {
        // GH#32: the index-status probe failed, so no compatibility evidence
        // exists. Readiness is unknown; it is not lexical-only, and no index
        // rebuild can repair a probe failure.
        let reason = index_row
            .dimension_compatibility
            .mismatch_reason
            .clone()
            .unwrap_or_else(|| "semantic index status could not be probed".to_string());
        let mut degraded = vec![ModelLifecycleDegradation::new(
            "model_lifecycle_unknown",
            "warning",
            format!("Semantic readiness is unknown (not probed), not unavailable: {reason}."),
            Some(MODEL_LIFECYCLE_NOT_PROBED_REPAIR),
        )];
        degraded.extend(index_row.degraded.clone());
        return ModelLifecycleSemanticReadiness {
            state: "unknown",
            mode: "unknown",
            selected_model_id: Some(selected.id.clone()),
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: index_row.dimension_compatibility.clone(),
            degraded,
        };
    }
    if selected_model.dimension_compatibility.compatible == Some(true)
        && index_row.dimension_compatibility.compatible == Some(true)
    {
        return ModelLifecycleSemanticReadiness {
            state: "available",
            mode: "semantic",
            selected_model_id: Some(selected.id.clone()),
            selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
            dimension_compatibility: selected_model.dimension_compatibility.clone(),
            degraded: Vec::new(),
        };
    }

    ModelLifecycleSemanticReadiness {
        state: "unknown",
        mode: "unknown",
        selected_model_id: Some(selected.id.clone()),
        selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
        dimension_compatibility: selected_model.dimension_compatibility.clone(),
        degraded: vec![ModelLifecycleDegradation::new(
            "model_lifecycle_unknown",
            "warning",
            "Semantic model and index compatibility evidence is incomplete.",
            Some("ee index rebuild --workspace ."),
        )],
    }
}

fn lexical_dimension_compatibility(
    mismatch_reason: Option<&'static str>,
    repair: Option<&'static str>,
) -> ModelLifecycleDimensionCompatibility {
    ModelLifecycleDimensionCompatibility {
        expected_dimension: None,
        actual_dimension: None,
        index_dimension: None,
        distance_metric: None,
        vector_dtype: None,
        compatible: None,
        rule: "lexical_no_dimension",
        mismatch_reason: mismatch_reason.map(str::to_string),
        repair: repair.map(str::to_string),
    }
}

fn index_health_degradations(
    health: IndexHealth,
    last_check_error: Option<&str>,
) -> Vec<ModelLifecycleDegradation> {
    match health {
        IndexHealth::Ready => Vec::new(),
        IndexHealth::Stale => vec![ModelLifecycleDegradation::new(
            "index_stale",
            "high",
            "Search index is stale relative to database generation.",
            Some("ee index rebuild --workspace ."),
        )],
        IndexHealth::Missing => vec![ModelLifecycleDegradation::new(
            "index_missing",
            "medium",
            "Search index is missing.",
            Some("ee index rebuild --workspace ."),
        )],
        IndexHealth::Corrupt => vec![ModelLifecycleDegradation::new(
            "index_corrupt",
            "high",
            last_check_error.unwrap_or("Search index metadata is corrupt."),
            Some("ee index rebuild --workspace ."),
        )],
    }
}

fn index_status_error_degradation(
    error: &crate::core::index::IndexStatusError,
) -> Vec<ModelLifecycleDegradation> {
    vec![ModelLifecycleDegradation::new(
        "search_index_degraded",
        "high",
        format!("Failed to inspect search index status: {error}"),
        Some("ee doctor --json"),
    )]
}

fn read_model_lifecycle_index_metadata(
    index_dir: &Path,
) -> Result<ModelLifecycleIndexMetadata, String> {
    let meta_path = index_dir.join(MODEL_LIFECYCLE_INDEX_METADATA_FILE);
    let Some(content) = read_model_lifecycle_index_metadata_contents(&meta_path)? else {
        return Ok(ModelLifecycleIndexMetadata::default());
    };
    let parsed: serde_json::Value = serde_json::from_str(&content).map_err(|error| {
        format!(
            "failed to parse model lifecycle index metadata '{}': {error}",
            meta_path.display()
        )
    })?;
    let object = parsed.as_object().ok_or_else(|| {
        format!(
            "model lifecycle index metadata '{}' must be a JSON object",
            meta_path.display()
        )
    })?;
    let stored_model_hash = first_string(
        &parsed,
        &[
            "storedModelHash",
            "stored_model_hash",
            "modelHash",
            "model_hash",
            "contentHash",
            "content_hash",
        ],
    )
    .and_then(|hash| normalize_blake3_hash(&hash));
    let derived_from = object
        .get("derivedFrom")
        .or_else(|| object.get("derived_from"))
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(redact_lifecycle_metadata_path)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(ModelLifecycleIndexMetadata {
        stored_model_id: first_string(
            &parsed,
            &[
                "storedModelId",
                "stored_model_id",
                "modelId",
                "model_id",
                "embeddingModelId",
                "embedding_model_id",
            ],
        ),
        stored_model_revision: first_string(
            &parsed,
            &[
                "storedModelRevision",
                "stored_model_revision",
                "modelRevision",
                "model_revision",
            ],
        ),
        stored_model_hash,
        stored_dimension: first_u32(
            &parsed,
            &[
                "storedDimension",
                "stored_dimension",
                "dimension",
                "embeddingDimension",
                "embedding_dimension",
            ],
        ),
        stored_distance_metric: first_string(
            &parsed,
            &[
                "storedDistanceMetric",
                "stored_distance_metric",
                "distanceMetric",
                "distance_metric",
            ],
        ),
        stored_vector_dtype: first_string(
            &parsed,
            &[
                "storedVectorDtype",
                "stored_vector_dtype",
                "vectorDtype",
                "vector_dtype",
            ],
        ),
        derived_from,
    })
}

fn read_model_lifecycle_index_metadata_contents(
    meta_path: &Path,
) -> Result<Option<String>, String> {
    let metadata = match fs::symlink_metadata(meta_path) {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        Ok(_) => {
            return Err(format!(
                "index metadata '{}' is not a regular file",
                meta_path.display()
            ));
        }
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(error) => {
            return Err(format!(
                "failed to inspect index metadata '{}': {error}",
                meta_path.display()
            ));
        }
    };
    if metadata.len() > MODEL_LIFECYCLE_INDEX_METADATA_LIMIT {
        return Err(format!(
            "index metadata '{}' exceeds the {MODEL_LIFECYCLE_INDEX_METADATA_LIMIT} byte cap",
            meta_path.display()
        ));
    }
    let file = fs::File::open(meta_path).map_err(|error| {
        format!(
            "failed to read index metadata '{}': {error}",
            meta_path.display()
        )
    })?;
    let mut bytes = Vec::new();
    file.take(MODEL_LIFECYCLE_INDEX_METADATA_LIMIT.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            format!(
                "failed to read index metadata '{}': {error}",
                meta_path.display()
            )
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MODEL_LIFECYCLE_INDEX_METADATA_LIMIT {
        return Err(format!(
            "index metadata '{}' exceeds the {MODEL_LIFECYCLE_INDEX_METADATA_LIMIT} byte cap during read",
            meta_path.display()
        ));
    }
    String::from_utf8(bytes).map(Some).map_err(|error| {
        format!(
            "index metadata '{}' is not valid UTF-8: {error}",
            meta_path.display()
        )
    })
}

fn first_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(|value| value.as_str()))
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
}

fn first_u32(value: &serde_json::Value, keys: &[&str]) -> Option<u32> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(|value| value.as_u64()))
        .and_then(|value| u32::try_from(value).ok())
}

fn model_lifecycle_local_source_path(source: &str, workspace_path: &Path) -> Option<PathBuf> {
    if source.contains("://") || source.starts_with("urn:") || source.starts_with("model:") {
        return None;
    }
    let path = Path::new(source);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_path.join(path)
    })
}

fn redact_lifecycle_source_uri(source: &str, workspace_path: &Path) -> String {
    if source.contains("://") || source.starts_with("urn:") || source.starts_with("model:") {
        return short_hashed_path(source);
    }
    let path = Path::new(source);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_path.join(path)
    };
    redact_lifecycle_path(&absolute, workspace_path)
}

fn redact_lifecycle_metadata_path(value: &str) -> String {
    if value.starts_with('/') || value.contains("://") {
        short_hashed_path(value)
    } else {
        value.trim_start_matches("./").to_string()
    }
}

fn redact_lifecycle_path(path: &Path, workspace_path: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(workspace_path) {
        let rendered = relative.to_string_lossy();
        let trimmed = rendered.trim_start_matches("./");
        if trimmed.is_empty() {
            ".".to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        short_hashed_path(&path.to_string_lossy())
    }
}

fn short_hashed_path(value: &str) -> String {
    let digest = blake3::hash(value.as_bytes()).to_hex().to_string();
    format!("hashed:{}", &digest[..12])
}

fn normalize_blake3_hash(value: &str) -> Option<String> {
    let hex = value.strip_prefix("blake3:")?;
    if hex.len() == 64 && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Some(format!("blake3:{}", hex.to_ascii_lowercase()))
    } else {
        None
    }
}

fn hash_model_asset(path: &Path) -> Result<String, std::io::Error> {
    let mut file = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("blake3:{}", hasher.finalize().to_hex()))
}

fn redact_model_source_uri(value: &str) -> String {
    // Remove paths before a secret scanner can insert a bracketed marker
    // inside one. Otherwise the path scanner stops at that marker's `]`
    // and leaves malformed public output such as `[REDACTED_PATH]]`.
    let paths_redacted = redact_model_source_path_like_segments(value);
    crate::policy::redact_secret_like_content(&paths_redacted).content
}

fn redact_model_source_path_like_segments(value: &str) -> String {
    // bd-redactor-prefix-divergence-lsy52: one of twenty hand-copied
    // prefix lists, replaced by the shared start predicate, which also
    // recognises Windows drive paths and UNC shares this walker could not
    // reach (it scanned only for '/'). The boundary stays local.
    crate::util::redact_path_like_segments(value, model_source_path_boundary)
}

fn model_source_path_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '?' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';')
}

fn resolve_workspace_path(path: &Path) -> Result<PathBuf, DomainError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    match absolute.canonicalize() {
        Ok(canonical) => Ok(canonical),
        Err(error) => Err(DomainError::Configuration {
            message: format!(
                "Failed to resolve workspace {}: {error}",
                absolute.display()
            ),
            repair: Some("ee init --workspace .".to_string()),
        }),
    }
}

/// The database the model commands read, honoring `[storage].database_path`.
///
/// That override is read from `.ee/config.toml`, and the read refuses a
/// symlinked `.ee` with a generic config error. With no database named, the
/// default store sits under that same `.ee`, so report the store's own symlink
/// refusal first, as these commands did before the override existed. Both
/// outcomes are refusals; only the reported cause and repair differ.
fn resolve_model_database_path(
    workspace_path: &Path,
    database_path: Option<&Path>,
) -> Result<PathBuf, DomainError> {
    crate::core::config_surface::resolve_workspace_database_path(workspace_path, database_path)
        .map_err(|error| {
            if database_path.is_none()
                && let Err(symlink_error) = ensure_no_model_database_symlink_components(
                    &workspace_path.join(".ee").join(DEFAULT_DB_FILE),
                )
            {
                return symlink_error;
            }
            DomainError::Configuration {
                message: format!("Failed to resolve storage.database_path: {error}"),
                repair: Some(
                    "Run `ee config get storage.database_path` and check `--database`, `EE_DATABASE_PATH`, or `[storage].database_path` in `.ee/config.toml`."
                        .to_owned(),
                ),
            }
        })
}

fn resolved_database_path(
    workspace_path: &Path,
    database_path: Option<&Path>,
) -> Result<PathBuf, DomainError> {
    let path = resolve_model_database_path(workspace_path, database_path)?;

    ensure_no_model_database_symlink_components(&path)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(path),
        Ok(_) => Err(DomainError::Storage {
            message: format!("Database path {} is not a regular file", path.display()),
            repair: Some(
                "Replace it with an ee database file or run `ee init --workspace .`.".to_string(),
            ),
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Err(crate::core::storeless_workspace_error(&path))
        }
        Err(error) if error.kind() == ErrorKind::NotADirectory => Err(DomainError::Storage {
            message: format!("Database path {} is not reachable: {error}", path.display()),
            repair: Some("ee init --workspace .".to_string()),
        }),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect database path {}: {error}",
                path.display()
            ),
            repair: Some("Check workspace permissions or run `ee doctor --json`.".to_string()),
        }),
    }
}

fn model_fetch_database_path(
    workspace_path: &Path,
    database_path: Option<&Path>,
) -> Result<Option<PathBuf>, DomainError> {
    match resolved_database_path(workspace_path, database_path) {
        Ok(path) => Ok(Some(path)),
        // An explicit database selector is still authoritative. Only an absent
        // implicit workspace store opts out of registration; corrupt, unreadable,
        // and symlinked stores must retain their existing diagnostics.
        Err(DomainError::WorkspaceStoreMissing { .. }) if database_path.is_none() => Ok(None),
        Err(error) => Err(error),
    }
}

fn ensure_no_model_database_symlink_components(path: &Path) -> Result<(), DomainError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(DomainError::Storage {
                    message: format!(
                        "Database path {} contains symlink component {}",
                        path.display(),
                        current.display()
                    ),
                    repair: Some(
                        "Use a real ee database path inside the workspace and rerun `ee init --workspace .` if needed."
                            .to_string(),
                    ),
                });
            }
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(());
            }
            Err(error) => {
                return Err(DomainError::Storage {
                    message: format!(
                        "Failed to inspect database path component {}: {error}",
                        current.display()
                    ),
                    repair: Some(
                        "Check workspace permissions or run `ee doctor --json`.".to_string(),
                    ),
                });
            }
        }
    }
    Ok(())
}

fn resolve_workspace_id(
    connection: &DbConnection,
    workspace_path: &Path,
) -> Result<String, DomainError> {
    let path_str = workspace_path.to_string_lossy().into_owned();
    let requested = crate::core::workspace::stable_workspace_id(workspace_path);
    crate::core::workspace::select_existing_workspace_row(
        connection,
        &requested,
        &[workspace_path],
    )?
    .map(|workspace| workspace.id)
    .ok_or_else(|| DomainError::Configuration {
        message: format!("Workspace not registered for path {path_str}"),
        repair: Some("ee init --workspace .".to_string()),
    })
}

fn ensure_bundled_embedding_model_registered_for_status(
    connection: &DbConnection,
    workspace_id: &str,
) -> Result<(), DomainError> {
    ensure_bundled_embedding_model_registered(connection, workspace_id)
        .map(|_| ())
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to register bundled embedding model",
                Some("ee model status --workspace . --json".to_string()),
            )
        })
}

/// Build the reusable model-lifecycle report for non-`ee model status`
/// surfaces that already hold a DB connection.
pub fn build_model_lifecycle_report_for_workspace(
    workspace_path: &Path,
    database_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> Result<ModelLifecycleReport, DomainError> {
    build_model_lifecycle_report_for_workspace_with_selection(
        workspace_path,
        database_path,
        connection,
        |connection, workspace_id| {
            Ok((
                selected_embedding_registry_model_id(connection, workspace_id)?,
                verified_default_local_model_available_for_workspace(connection, workspace_id)?,
            ))
        },
        None,
    )
}

/// Reuse an index inspection made on this caller's pinned source snapshot.
/// The caller must retain the lease for `index_status.index_dir` through this
/// call. Registry selection and model assets are still inspected here; only
/// the duplicate index probe is omitted. In particular, the selected retained
/// generation must not be replaced with a probe of the default live path.
pub(crate) fn build_model_lifecycle_report_for_workspace_with_index_status(
    workspace_path: &Path,
    database_path: Option<&Path>,
    connection: &DbConnection,
    index_status: IndexStatusReport,
) -> Result<ModelLifecycleReport, DomainError> {
    build_model_lifecycle_report_for_workspace_with_selection(
        workspace_path,
        database_path,
        Some(connection),
        |connection, workspace_id| {
            Ok((
                selected_embedding_registry_model_id(connection, workspace_id)?,
                verified_default_local_model_available_for_workspace(connection, workspace_id)?,
            ))
        },
        Some(index_status),
    )
}

/// Keep selection explicit through inspection and compatibility. Production
/// resolves it from the workspace; fixtures supply their own identity without
/// changing the process embedder or depending on a machine model cache.
fn build_model_lifecycle_report_for_workspace_with_selection(
    workspace_path: &Path,
    database_path: Option<&Path>,
    connection: Option<&DbConnection>,
    resolve_selection: impl FnOnce(&DbConnection, &str) -> Result<(Option<String>, bool), DbError>,
    index_status: Option<IndexStatusReport>,
) -> Result<ModelLifecycleReport, DomainError> {
    let workspace_path = resolve_workspace_path(workspace_path)?;
    let database_path = if connection.is_some() {
        let path = resolve_model_database_path(&workspace_path, database_path)?;
        ensure_no_model_database_symlink_components(&path)?;
        path
    } else {
        resolved_database_path(&workspace_path, database_path)?
    };

    let caller_holds_snapshot = connection.is_some();
    let owned_connection;
    let connection = match connection {
        Some(connection) => connection,
        None => {
            owned_connection = DbConnection::open_file(&database_path).map_err(|error| {
                db_error_to_domain(
                    error,
                    "Failed to open database",
                    Some("ee init --workspace .".to_string()),
                )
            })?;
            &owned_connection
        }
    };
    let workspace_id = resolve_workspace_id(connection, &workspace_path)?;
    ensure_bundled_embedding_model_registered_for_status(connection, &workspace_id)?;
    let entries = connection
        .list_model_registry_entries(&workspace_id)
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to list model registry entries",
                Some("ee doctor".to_string()),
            )
        })?;
    let (selected_id, cached_default_model_available) =
        resolve_selection(connection, &workspace_id).map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to resolve the selected embedding model",
                Some("ee model status --workspace . --json".to_string()),
            )
        })?;
    let selected_embedding_entry = selected_id
        .as_deref()
        .and_then(|selected_id| entries.iter().find(|entry| entry.id == selected_id));

    // A caller-supplied connection owns its transaction state; the probe must
    // never open a nested read snapshot on it (GH#32).
    Ok(match index_status {
        Some(index_status) => build_model_lifecycle_report_with_index_status(
            &workspace_path,
            &database_path,
            &entries,
            selected_embedding_entry,
            cached_default_model_available,
            Ok(index_status),
        ),
        None => build_model_lifecycle_report(
            &workspace_path,
            &database_path,
            connection,
            caller_holds_snapshot,
            &entries,
            selected_embedding_entry,
            cached_default_model_available,
        ),
    })
}

/// Build a `ee model status` report.
pub fn build_model_status_report(
    options: &ModelStatusOptions<'_>,
) -> Result<ModelStatusReport, DomainError> {
    build_model_status_report_with_posture(options, |connection, workspace_id, index_dir| {
        Ok((
            current_embedding_posture(connection, workspace_id, index_dir)?,
            verified_default_local_model_available_for_workspace(connection, workspace_id)?,
        ))
    })
}

fn build_model_status_report_with_posture(
    options: &ModelStatusOptions<'_>,
    observe_posture: impl FnOnce(
        &DbConnection,
        &str,
        &Path,
    ) -> Result<(EmbeddingPosture, bool), DbError>,
) -> Result<ModelStatusReport, DomainError> {
    let manifest = bundled_rerank_model_manifest()?;
    let workspace_path = resolve_workspace_path(options.workspace_path)?;
    let database_path = resolved_database_path(&workspace_path, options.database_path)?;
    let connection = DbConnection::open_file(&database_path).map_err(|error| {
        db_error_to_domain(
            error,
            "Failed to open database",
            Some("ee init --workspace .".to_string()),
        )
    })?;
    let workspace_id = resolve_workspace_id(&connection, &workspace_path)?;
    ensure_bundled_embedding_model_registered_for_status(&connection, &workspace_id)?;

    let entries = connection
        .list_model_registry_entries(&workspace_id)
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to list model registry entries",
                Some("ee doctor".to_string()),
            )
        })?;

    let registered_count = entries.len();
    let available_count = entries
        .iter()
        .filter(|entry| entry.status.as_str() == "available")
        .count();

    let reranker_registered_count = entries
        .iter()
        .filter(|entry| entry_is_reranker(entry))
        .count();
    let reranker_available_entries: Vec<_> = entries
        .iter()
        .filter(|entry| entry_is_available_reranker(entry))
        .collect();
    let reranker = ModelStatusReranker {
        registered_count: reranker_registered_count,
        available_count: reranker_available_entries.len(),
        available_model_ids: reranker_available_entries
            .iter()
            .map(|entry| entry.model_name.clone())
            .collect(),
        selected_registry_entry: reranker_available_entries
            .first()
            .map(|entry| (*entry).clone())
            .map(ModelRegistryEntryView::from_stored),
        manifest: manifest.clone(),
        fetch_command: format!("ee model fetch {DEFAULT_RERANK_MODEL_ALIAS}"),
    };

    let index_dir = crate::core::config_surface::resolve_workspace_index_dir(
        &workspace_path,
        Some(&database_path),
        None,
    )
    .map_err(|error| DomainError::Configuration {
        message: format!("Failed to resolve storage.index_dir: {error}"),
        repair: Some(
            "Run `ee config get storage.index_dir` and check `--index-dir`, `EE_INDEX_DIR`, or `[storage].index_dir` in `.ee/config.toml`."
                .to_owned(),
        ),
    })?;
    let (embedding_posture, cached_default_model_available) =
        observe_posture(&connection, &workspace_id, &index_dir).map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to build embedding posture",
                Some("ee index reembed --workspace .".to_string()),
            )
        })?;
    let selected_embedding_entry =
        embedding_posture
            .selected_registry_model
            .as_ref()
            .and_then(|selected| {
                entries
                    .iter()
                    .find(|entry| entry.id == selected.id)
                    .cloned()
            });
    let selected_registry_entry = selected_embedding_entry
        .clone()
        .map(ModelRegistryEntryView::from_stored);
    let active =
        ModelStatusActive::from_embedding_posture(embedding_posture, selected_registry_entry);

    let mut degradations = Vec::new();
    if registered_count == 0 {
        degradations.push(DEG_NO_REGISTRY_ENTRIES);
    } else if active.selected_registry_entry.is_none() {
        degradations.push(DEG_NO_AVAILABLE_MODEL);
    }
    if entries.iter().any(entry_exceeds_semantic_dimension_budget) {
        degradations.push(DEG_SEMANTIC_DIMENSION_EXCEEDS_BUDGET);
    }
    degradations.extend(rerank_model_degradations(
        &entries,
        &manifest,
        reranker_registered_count,
        reranker_available_entries.len(),
    ));
    let model_lifecycle = build_model_lifecycle_report(
        &workspace_path,
        &database_path,
        &connection,
        false,
        &entries,
        selected_embedding_entry.as_ref(),
        cached_default_model_available,
    );

    let staging_inventory = crate::core::index_download_backoff::inspect_staging_dirs_default();
    let staging_dirs = ModelStagingDirsReport::from_inventory(&staging_inventory);

    Ok(ModelStatusReport {
        schema: MODEL_STATUS_SCHEMA_V2,
        workspace_path,
        database_path,
        active,
        reranker,
        model_lifecycle,
        staging_dirs,
        registered_count,
        available_count,
        degradations,
    })
}

fn entry_exceeds_semantic_dimension_budget(entry: &StoredModelRegistryEntry) -> bool {
    entry_is_available_embedding(entry)
        && entry.dimension.is_some_and(|dimension| {
            dimension > SemanticModelAdmissibilityBudget::local_default().max_dimension
        })
}

fn entry_is_available_embedding(entry: &StoredModelRegistryEntry) -> bool {
    entry.purpose.as_str() == "embedding" && entry.status.as_str() == "available"
}

fn entry_is_reranker(entry: &StoredModelRegistryEntry) -> bool {
    entry.purpose.as_str() == "reranker"
}

fn entry_is_available_reranker(entry: &StoredModelRegistryEntry) -> bool {
    entry_is_reranker(entry) && entry.status.as_str() == "available"
}

/// Build a `ee model list` report.
pub fn build_model_list_report(
    options: &ModelListOptions<'_>,
) -> Result<ModelListReport, DomainError> {
    let manifest = bundled_rerank_model_manifest()?;
    let workspace_path = resolve_workspace_path(options.workspace_path)?;
    let database_path = resolved_database_path(&workspace_path, options.database_path)?;
    let connection = DbConnection::open_file(&database_path).map_err(|error| {
        db_error_to_domain(
            error,
            "Failed to open database",
            Some("ee init --workspace .".to_string()),
        )
    })?;
    let workspace_id = resolve_workspace_id(&connection, &workspace_path)?;
    ensure_bundled_embedding_model_registered_for_status(&connection, &workspace_id)?;

    let entries = connection
        .list_model_registry_entries(&workspace_id)
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to list model registry entries",
                Some("ee doctor".to_string()),
            )
        })?;

    let mut degradations = Vec::new();
    if entries.is_empty() {
        degradations.push(DEG_NO_REGISTRY_ENTRIES);
    } else if !entries.iter().any(entry_is_available_embedding) {
        degradations.push(DEG_NO_AVAILABLE_MODEL);
    }
    let reranker_registered_count = entries
        .iter()
        .filter(|entry| entry_is_reranker(entry))
        .count();
    let reranker_available_count = entries
        .iter()
        .filter(|entry| entry_is_available_reranker(entry))
        .count();
    degradations.extend(rerank_model_degradations(
        &entries,
        &manifest,
        reranker_registered_count,
        reranker_available_count,
    ));

    Ok(ModelListReport {
        schema: MODEL_LIST_SCHEMA_V1,
        workspace_path,
        database_path,
        workspace_id,
        entries: entries
            .into_iter()
            .map(ModelRegistryEntryView::from_stored)
            .collect(),
        degradations,
    })
}

/// Parse and validate the bundled manifest for the default rerank model.
pub fn bundled_rerank_model_manifest() -> Result<RerankModelManifest, DomainError> {
    let manifest: RerankModelManifest =
        serde_json::from_str(RERANK_MODEL_MANIFEST_JSON).map_err(|error| {
            DomainError::Configuration {
                message: format!("Bundled rerank model manifest is invalid JSON: {error}"),
                repair: Some("Fix src/data/rerank_model_manifest.json.".to_string()),
            }
        })?;
    manifest
        .validate()
        .map_err(|message| DomainError::Configuration {
            message,
            repair: Some("Fix src/data/rerank_model_manifest.json.".to_string()),
        })?;
    Ok(manifest)
}

/// Fetch a pinned model and select it for the requested workspace when present.
pub fn fetch_model(options: &ModelFetchOptions<'_>) -> Result<ModelFetchReport, DomainError> {
    if let Some(model) = resolve_embedding_model_request(options.model_id)? {
        return fetch_registered_embedding_model(options, &model);
    }
    fetch_rerank_model(options)
}

fn resolve_embedding_model_request(
    model_id: &str,
) -> Result<Option<RegisteredModel2Vec>, DomainError> {
    let model_id = model_id.trim();
    let name = if model_id.eq_ignore_ascii_case(DEFAULT_EMBEDDING_MODEL_ALIAS) {
        BUNDLED_EMBEDDING_MODEL_ID
    } else if let Some((owner, name)) = model_id.split_once('/')
        && owner.eq_ignore_ascii_case("minishlab")
    {
        name
    } else {
        model_id
    };
    RegisteredModel2Vec::builtin(name)
        .transpose()
        .map_err(|error| DomainError::Configuration {
            message: format!("Pinned embedding model registration is invalid: {error}"),
            repair: None,
        })
}

fn embedding_model_fetch_name(model_id: &str) -> &str {
    if model_id.eq_ignore_ascii_case(BUNDLED_EMBEDDING_MODEL_ID) {
        DEFAULT_EMBEDDING_MODEL_ALIAS
    } else {
        model_id
    }
}

fn embedding_model_fetch_destination(
    model_root: &Path,
    model: &RegisteredModel2Vec,
) -> Result<PathBuf, DomainError> {
    let destination = model2vec_model_destination_dir(model_root, model);
    if destination == model_root {
        return Ok(destination);
    }
    // An operator-chosen basename can still name this model directly. Keep
    // using that verified directory instead of placing a second copy inside it.
    if model2vec_model_dir_verification(model, model_root).is_ok() {
        return Ok(model_root.to_path_buf());
    }
    // A direct model-directory override is not a model-store root. Nesting a
    // sibling there invalidates the existing model's strict artifact manifest.
    // Even incomplete model artifacts must not be silently treated as a store.
    if model
        .download_manifest()
        .files
        .iter()
        .any(|file| fs::symlink_metadata(model_root.join(&file.name)).is_ok())
    {
        let fetch_name = embedding_model_fetch_name(model2vec_model_name(model));
        return Err(DomainError::Configuration {
            message: format!(
                "Model root {} contains direct model artifacts that do not verify for {}. Select a parent model-store directory or clear EE_EMBED_MODEL_DIR before fetching this model.",
                model_root.display(),
                model2vec_model_name(model),
            ),
            repair: Some(format!(
                "EE_EMBED_MODEL_DIR= ee model fetch {fetch_name} --workspace ."
            )),
        });
    }
    Ok(destination)
}

fn fetch_registered_embedding_model(
    options: &ModelFetchOptions<'_>,
    model: &RegisteredModel2Vec,
) -> Result<ModelFetchReport, DomainError> {
    let model_name = model2vec_model_name(model);
    let fetch_name = embedding_model_fetch_name(model_name);
    if options.from_file.is_some() {
        return Err(DomainError::Usage {
            message: format!(
                "{fetch_name} is fetched from the pinned frankensearch manifest; --from-file is only supported for rerank artifacts"
            ),
            repair: Some(format!("ee model fetch {fetch_name}")),
        });
    }

    let workspace_path = resolve_workspace_path(options.workspace_path)?;
    let database_path = model_fetch_database_path(&workspace_path, options.database_path)?;
    let registration = database_path
        .as_ref()
        .map(|path| {
            let connection = DbConnection::open_file(path).map_err(|error| {
                db_error_to_domain(
                    error,
                    "Failed to open database",
                    Some("ee doctor --json".to_string()),
                )
            })?;
            let workspace_id = resolve_workspace_id(&connection, &workspace_path)?;
            Ok::<_, DomainError>((connection, workspace_id))
        })
        .transpose()?;

    let model_root = options
        .model_store_root
        .map(Path::to_path_buf)
        .unwrap_or_else(default_embedder_model_root);
    let stored_path = embedding_model_fetch_destination(&model_root, model)?;
    let manifest = model.download_manifest();
    let content_length_bytes = manifest.total_size_bytes();
    let source_path = PathBuf::from(format!(
        "https://huggingface.co/{}/tree/{}",
        manifest.repo, manifest.revision
    ));
    // bd-vlkfk: a present model whose `.verified` receipt went stale (a chmod
    // or chown bumps ctime) is hashed in full by every process that loads it,
    // and nothing on the load path re-mints: Frankensearch's cached verify
    // never writes, and ee keeps only a process-local proof (e20a87bc1).
    // `model fetch` already declares writes to the model store, so it
    // refreshes the receipt here through Frankensearch's own minting API: one
    // full SHA-256 pass, refused if the files change meanwhile. A failure
    // (corrupt bytes, a read-only directory) leaves fetch on its usual path.
    if stored_path.is_dir() && !is_verification_cached(manifest, &stored_path) {
        if let Err(error) = verify_dir_and_record(manifest, &stored_path) {
            tracing::warn!(
                target: "ee::model",
                model = model_name,
                path = %stored_path.display(),
                %error,
                "could not refresh the model verification receipt"
            );
        }
    }
    // Keep the successful load: a cached fetch must not parse the large
    // tokenizer and allocate the embedding matrix twice.
    let cached = load_model2vec_model(&stored_path, model).ok();
    let was_cached = cached.is_some();
    let loaded = if let Some(loaded) = cached {
        crate::core::index::reclaim_model_staging_dirs(&stored_path);
        loaded
    } else {
        download_embedding_manifest(manifest, &stored_path)?;
        load_model2vec_model(&stored_path, model).map_err(|error| DomainError::Configuration {
            message: format!(
                "Pinned embedding model {model_name} downloaded to {} but failed to load: {error}",
                stored_path.display()
            ),
            repair: Some(format!("ee model fetch {fetch_name}")),
        })?
    };
    let hash_blake3 = crate::core::index::embedding_model_content_hash(&loaded)
        .trim_start_matches("blake3:")
        .to_string();
    let hash_sha256 = model_manifest_sha256_fingerprint(manifest);
    let registry_entry = registration
        .as_ref()
        .map(|(connection, workspace_id)| {
            register_fetched_embedding_model(
                connection,
                workspace_id,
                &loaded,
                &stored_path,
                was_cached,
                content_length_bytes,
            )
        })
        .transpose()?;

    Ok(ModelFetchReport {
        schema: MODEL_FETCH_SCHEMA_V2,
        workspace_path,
        database_path,
        model_id: model_name.to_string(),
        model_purpose: "embedding",
        source_path,
        stored_path,
        copied: !was_cached,
        content_length_bytes,
        hash_blake3,
        hash_sha256,
        registry_entry,
    })
}

fn register_fetched_embedding_model(
    connection: &DbConnection,
    workspace_id: &str,
    loaded: &Model2VecEmbedder,
    stored_path: &Path,
    was_cached: bool,
    content_length_bytes: u64,
) -> Result<ModelRegistryEntryView, DomainError> {
    let input =
        active_embedding_registry_input_with_source(workspace_id, loaded, Some(stored_path))
            .map_err(|error| DomainError::Configuration {
                message: format!(
                    "Failed to admit downloaded embedding model for registration: {error}"
                ),
                repair: Some("ee model status --workspace . --json".to_string()),
            })?
            .ok_or_else(|| DomainError::Configuration {
                message: "Downloaded embedding model is not ready for registration".to_string(),
                repair: Some("ee model status --workspace . --json".to_string()),
            })?;
    let audit_details = serde_json::json!({
        "schema": MODEL_FETCH_SCHEMA_V2,
        "modelId": input.model_name,
        "modelPurpose": "embedding",
        "storedPath": stored_path.to_string_lossy(),
        "downloaded": !was_cached,
        "downloadSizeBytes": content_length_bytes,
    })
    .to_string();
    // Selection, deactivation of other local embedding models, and the audit
    // are one durable transition. A failed fetch leaves the previous workspace
    // selection intact; a successful switch requires rebuilding its index.
    let registry_entry = connection
        .select_model2vec_embedding(
            &generate_model_registry_id(),
            &input,
            &crate::db::generate_audit_id(),
            &audit_details,
        )
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to select downloaded embedding model",
                Some("ee model status --workspace . --json".to_string()),
            )
        })?;

    Ok(ModelRegistryEntryView::from_stored(registry_entry))
}

fn download_embedding_manifest(
    manifest: &ModelManifest,
    destination: &Path,
) -> Result<(), DomainError> {
    let fetch_name = embedding_model_fetch_name(&manifest.id);
    let fetch_command = format!("ee model fetch {fetch_name}");
    if !crate::core::index::embedding_download_allowed() {
        return Err(DomainError::Configuration {
            message: format!(
                "Pinned embedding model {} is unavailable locally and network downloads are disabled by EE_EMBED_DOWNLOAD=off.",
                manifest.id
            ),
            repair: Some(format!(
                "Populate the model cache from a verified offline copy, or explicitly set EE_EMBED_DOWNLOAD=auto and rerun {fetch_command}."
            )),
        });
    }
    let manifest = manifest.clone();
    let destination = destination.to_path_buf();
    let runtime_repair = fetch_command.clone();
    crate::core::run_cli_future(async move {
        // Invariant: run_cli_future's block_on installs an ambient runtime Cx.
        #[allow(clippy::expect_used)]
        let cx = asupersync::Cx::current()
            .expect("run_cli_future's block_on installs an ambient runtime Cx");
        let downloader = ModelDownloader::with_defaults();
        let consent = DownloadConsent::granted(ConsentSource::Programmatic);
        let mut lifecycle = ModelLifecycle::new(manifest.clone(), consent);
        let download = async {
            let staged = downloader
                .download_model(&cx, &manifest, &destination, &mut lifecycle, |_| {})
                .await?;
            manifest.promote_verified_installation(&staged, &destination)?;
            Ok::<(), frankensearch::SearchError>(())
        };
        // Race the download against a bounded deadline. On timeout the inner
        // future is dropped, which synchronously closes the stalled socket, and
        // `block_on` returns the Elapsed branch instead of parking forever.
        let outcome =
            asupersync::time::TimeoutFuture::after(cx.now(), EMBEDDING_DOWNLOAD_TIMEOUT, download)
                .await;
        // The downloader empties but never removes its staging directory.
        crate::core::index::reclaim_model_staging_dirs(&destination);
        match outcome {
            Ok(result) => result.map_err(|error| DomainError::Configuration {
                message: format!("Failed to download pinned embedding model {}: {error}", manifest.id),
                repair: Some(
                    "Check network access, or set EE_EMBED_DOWNLOAD=off to prohibit network downloads; verified local models remain usable, with deterministic hash/lexical fallback only when none exists."
                        .to_string(),
                ),
            }),
            Err(_elapsed) => Err(DomainError::Configuration {
                message: format!(
                    "Pinned embedding model {} download exceeded its {}s time limit and was aborted (the connection most likely stalled)",
                    manifest.id,
                    EMBEDDING_DOWNLOAD_TIMEOUT.as_secs()
                ),
                repair: Some(format!(
                    "Retry `{fetch_command}`, or set EE_EMBED_DOWNLOAD=off to prohibit network downloads; verified local models remain usable, with deterministic hash/lexical fallback only when none exists."
                )),
            }),
        }
    })
    .map_err(|error| DomainError::Configuration {
        message: format!("Failed to start embedding model download runtime: {error}"),
        repair: Some(runtime_repair),
    })?
}

fn model_manifest_sha256_fingerprint(manifest: &ModelManifest) -> String {
    let mut hasher = Sha256::new();
    hasher.update(manifest.id.as_bytes());
    hasher.update([0]);
    hasher.update(manifest.repo.as_bytes());
    hasher.update([0]);
    hasher.update(manifest.revision.as_bytes());
    hasher.update([0]);
    let mut files = manifest.files.clone();
    files.sort_by(|left, right| left.name.cmp(&right.name));
    for file in files {
        hasher.update(file.name.as_bytes());
        hasher.update([0]);
        hasher.update(file.sha256.as_bytes());
        hasher.update([0]);
        hasher.update(file.size.to_string().as_bytes());
        hasher.update([0]);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Fetch and register the default rerank model.
/// Unpack a verified rerank model `.tar.zst` into its sibling directory
/// (`<stored_dir>/<stem>/`) so `load_verified_search_reranker` / `unpacked_rerank_model_dir`
/// can read the safetensors weights + tokenizer. Without this the reranker stays
/// `rerank_model_unavailable` on every search. Idempotent: skips when already
/// unpacked.
fn unpack_rerank_model_artifact(archive_path: &Path, stored_dir: &Path) -> Result<(), DomainError> {
    let stem = archive_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".tar.zst"))
        .ok_or_else(|| DomainError::Configuration {
            message: format!(
                "Rerank model artifact {} is not a .tar.zst archive",
                archive_path.display()
            ),
            repair: Some("Provide a .tar.zst rerank artifact.".to_string()),
        })?;
    let dest = stored_dir.join(stem);
    // Idempotent: a previous fetch already unpacked the loadable model.
    if dest.join("model_f32.safetensors").is_file() || dest.join("model.safetensors").is_file() {
        return Ok(());
    }
    fs::create_dir_all(&dest).map_err(|error| DomainError::Configuration {
        message: format!(
            "Failed to create unpacked rerank model dir {}: {error}",
            dest.display()
        ),
        repair: Some("Check model store permissions.".to_string()),
    })?;
    let file = fs::File::open(archive_path).map_err(|error| DomainError::Configuration {
        message: format!(
            "Failed to open rerank model archive {}: {error}",
            archive_path.display()
        ),
        repair: Some("Re-run model fetch with a readable artifact.".to_string()),
    })?;
    let decoder =
        zstd::stream::read::Decoder::new(file).map_err(|error| DomainError::Configuration {
            message: format!("Failed to zstd-decode rerank model archive: {error}"),
            repair: Some("Re-run model fetch with a valid .tar.zst artifact.".to_string()),
        })?;
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(&dest)
        .map_err(|error| DomainError::Configuration {
            message: format!(
                "Failed to unpack rerank model archive into {}: {error}",
                dest.display()
            ),
            repair: Some("Re-run model fetch with a valid .tar.zst artifact.".to_string()),
        })?;
    Ok(())
}

pub fn fetch_rerank_model(
    options: &ModelFetchOptions<'_>,
) -> Result<ModelFetchReport, DomainError> {
    if let Some(model) = resolve_embedding_model_request(options.model_id)? {
        return fetch_registered_embedding_model(options, &model);
    }

    let manifest = resolve_rerank_model_manifest(options.model_id)?;
    let Some(source_path) = options.from_file else {
        return Err(DomainError::Configuration {
            message: format!(
                "Network model fetch is not available in this build ({AUTOMATIC_REPAIR_UNAVAILABLE}); reranker import requires an operator-supplied, verified local artifact passed to --from-file."
            ),
            repair: None,
        });
    };

    let workspace_path = resolve_workspace_path(options.workspace_path)?;
    let database_path = resolved_database_path(&workspace_path, options.database_path)?;
    let source_artifact =
        read_verified_rerank_model_artifact(source_path, &manifest, "rerank model artifact")?;
    let content_length_bytes = source_artifact.content_length_bytes;
    let hash_blake3 = source_artifact.hash_blake3.clone();
    let hash_sha256 = source_artifact.hash_sha256.clone();

    let store_root = options
        .model_store_root
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(default_model_store_root)?;
    let stored_dir = store_root.join("rerank").join(&manifest.model_id);
    let stored_path = stored_dir.join(DEFAULT_RERANK_MODEL_ARTIFACT_NAME);
    ensure_no_model_artifact_symlink_components(&stored_dir, "model store directory")?;
    fs::create_dir_all(&stored_dir).map_err(|error| DomainError::Configuration {
        message: format!(
            "Failed to create rerank model store {}: {error}",
            stored_dir.display()
        ),
        repair: Some("Check model store permissions.".to_string()),
    })?;
    ensure_no_model_artifact_symlink_components(&stored_dir, "model store directory")?;
    let copied = match fs::symlink_metadata(&stored_path) {
        Ok(_) => {
            let existing_artifact = read_verified_rerank_model_artifact(
                &stored_path,
                &manifest,
                "existing rerank model artifact",
            )?;
            if existing_artifact.hash_blake3 != manifest.hash_blake3 {
                return Err(DomainError::Configuration {
                    message: format!(
                        "Existing rerank model artifact {} does not match the bundled manifest",
                        stored_path.display()
                    ),
                    repair: Some("Move the bad artifact aside and rerun model fetch.".to_string()),
                });
            }
            false
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            write_rerank_model_artifact(&stored_path, &source_artifact.bytes)?;
            true
        }
        Err(error) => {
            return Err(DomainError::Configuration {
                message: format!(
                    "Failed to inspect existing rerank model artifact {}: {error}",
                    stored_path.display(),
                ),
                repair: Some("Move the bad artifact aside and rerun model fetch.".to_string()),
            });
        }
    };

    // Unpack the verified archive into its sibling model dir so the reranker is
    // actually loadable; load_verified_search_reranker requires the unpacked directory.
    unpack_rerank_model_artifact(&stored_path, &stored_dir)?;

    let connection = DbConnection::open_file(&database_path).map_err(|error| {
        db_error_to_domain(
            error,
            "Failed to open database",
            Some("ee init --workspace .".to_string()),
        )
    })?;
    let workspace_id = resolve_workspace_id(&connection, &workspace_path)?;
    let registry_entry = match connection
        .find_model_registry_entry(
            &workspace_id,
            ModelProvider::External,
            &manifest.model_id,
            ModelPurpose::Reranker,
        )
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to inspect existing rerank model registry entry",
                Some("ee model status --workspace . --json".to_string()),
            )
        })? {
        Some(entry)
            if entry.status == ModelRegistryStatus::Available
                && entry
                    .content_hash
                    .as_deref()
                    .is_some_and(|hash| model_content_hash_matches_manifest(hash, &manifest)) =>
        {
            entry
        }
        Some(entry) if entry.status == ModelRegistryStatus::Available => {
            return Err(DomainError::Configuration {
                message: format!(
                    "Rerank model registry entry {} is available but does not match the bundled manifest",
                    entry.id
                ),
                repair: Some(
                    "Inspect the existing model entry before fetching again: ee model status --workspace . --json"
                        .to_string(),
                ),
            });
        }
        Some(entry) => {
            return Err(DomainError::Configuration {
                message: format!(
                    "Rerank model registry entry {} already exists with status {}",
                    entry.id, entry.status
                ),
                repair: Some(
                    "Use ee diag model-registry to inspect the stale entry before fetching again."
                        .to_string(),
                ),
            });
        }
        None => {
            let id = generate_model_registry_id();
            connection
                .insert_model_registry_entry(
                    &id,
                    &CreateModelRegistryInput {
                        workspace_id: workspace_id.clone(),
                        provider: ModelProvider::External,
                        model_name: manifest.model_id.clone(),
                        purpose: ModelPurpose::Reranker,
                        dimension: Some(manifest.inference_dimensions.output_dimension),
                        distance_metric: None,
                        status: ModelRegistryStatus::Available,
                        version: Some(manifest.model_id.clone()),
                        source_uri: Some(stored_path.to_string_lossy().into_owned()),
                        content_hash: Some(format!("blake3:{}", manifest.hash_blake3)),
                        metadata_json: Some(rerank_model_metadata_json(&manifest, &stored_path)?),
                        last_checked_at: Some(Utc::now().to_rfc3339()),
                    },
                )
                .map_err(|error| {
                    db_error_to_domain(
                        error,
                        "Failed to register rerank model",
                        Some("ee model status --workspace . --json".to_string()),
                    )
                })?;
            connection
                .get_model_registry_entry(&id)
                .map_err(|error| {
                    db_error_to_domain(
                        error,
                        "Failed to reload registered rerank model",
                        Some("ee model status --workspace . --json".to_string()),
                    )
                })?
                .ok_or_else(|| DomainError::Storage {
                    message: format!("Registered rerank model {id} was not readable"),
                    repair: Some("ee doctor --json".to_string()),
                })?
        }
    };

    connection
        .insert_audit(
            &crate::db::generate_audit_id(),
            &crate::db::CreateAuditInput {
                workspace_id: Some(workspace_id),
                actor: None,
                action: "model.fetched".to_string(),
                target_type: Some("model_registry".to_string()),
                target_id: Some(registry_entry.id.clone()),
                details: Some(
                    serde_json::json!({
                        "schema": MODEL_FETCH_SCHEMA_V2,
                        "modelId": manifest.model_id.clone(),
                        "storedPath": stored_path.to_string_lossy(),
                        "hashBlake3": hash_blake3.clone(),
                        "hashSha256": hash_sha256.clone(),
                        "copied": copied,
                    })
                    .to_string(),
                ),
            },
        )
        .map_err(|error| {
            db_error_to_domain(
                error,
                "Failed to audit rerank model fetch",
                Some("ee audit verify --workspace . --json".to_string()),
            )
        })?;

    Ok(ModelFetchReport {
        schema: MODEL_FETCH_SCHEMA_V2,
        workspace_path,
        database_path: Some(database_path),
        model_id: manifest.model_id,
        model_purpose: "reranker",
        source_path: source_path.to_path_buf(),
        stored_path,
        copied,
        content_length_bytes,
        hash_blake3,
        hash_sha256,
        registry_entry: Some(ModelRegistryEntryView::from_stored(registry_entry)),
    })
}

fn read_verified_rerank_model_artifact(
    path: &Path,
    manifest: &RerankModelManifest,
    label: &str,
) -> Result<VerifiedRerankArtifact, DomainError> {
    ensure_no_model_artifact_symlink_components(path, label)?;
    let metadata = fs::symlink_metadata(path).map_err(|error| DomainError::Configuration {
        message: format!("Failed to inspect {label} {}: {error}", path.display()),
        repair: Some("Pass a readable artifact path to --from-file.".to_string()),
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(DomainError::Configuration {
            message: format!("{label} {} is not a regular file", path.display()),
            repair: Some("Pass a regular model artifact file.".to_string()),
        });
    }
    if metadata.len() != manifest.content_length_bytes {
        return Err(rerank_artifact_length_mismatch(
            path,
            manifest,
            metadata.len(),
        ));
    }

    let file = open_model_artifact_file_for_read_no_follow(path).map_err(|error| {
        DomainError::Configuration {
            message: format!("Failed to read {label} {}: {error}", path.display()),
            repair: Some("Pass a readable artifact path to --from-file.".to_string()),
        }
    })?;
    let opened_metadata = file
        .metadata()
        .map_err(|error| DomainError::Configuration {
            message: format!(
                "Failed to inspect opened {label} {}: {error}",
                path.display()
            ),
            repair: Some("Pass a readable artifact path to --from-file.".to_string()),
        })?;
    if !opened_metadata.file_type().is_file() {
        return Err(DomainError::Configuration {
            message: format!("Opened {label} {} is not a regular file", path.display()),
            repair: Some("Pass a regular model artifact file.".to_string()),
        });
    }
    if opened_metadata.len() != manifest.content_length_bytes {
        return Err(rerank_artifact_length_mismatch(
            path,
            manifest,
            opened_metadata.len(),
        ));
    }

    let mut bytes = Vec::new();
    file.take(manifest.content_length_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| DomainError::Configuration {
            message: format!("Failed to read {label} {}: {error}", path.display()),
            repair: Some("Pass a readable artifact path to --from-file.".to_string()),
        })?;
    let content_length_bytes =
        u64::try_from(bytes.len()).map_err(|error| DomainError::Configuration {
            message: format!("Rerank model artifact is too large to measure: {error}"),
            repair: Some("Use the manifest-sized rerank artifact.".to_string()),
        })?;
    if content_length_bytes != manifest.content_length_bytes {
        return Err(rerank_artifact_length_mismatch(
            path,
            manifest,
            content_length_bytes,
        ));
    }

    let hash_blake3 = blake3_hash_hex(&bytes);
    let hash_sha256 = sha256_hash_hex(&bytes);
    if hash_blake3 != manifest.hash_blake3 || hash_sha256 != manifest.hash_sha256 {
        return Err(DomainError::Configuration {
            message: "Rerank model artifact hash mismatch against bundled manifest.".to_string(),
            repair: Some(format!(
                "Re-fetch {} from the manifest source and rerun with --from-file.",
                manifest.model_id
            )),
        });
    }

    Ok(VerifiedRerankArtifact {
        bytes,
        content_length_bytes,
        hash_blake3,
        hash_sha256,
    })
}

fn rerank_artifact_length_mismatch(
    path: &Path,
    manifest: &RerankModelManifest,
    actual_len: u64,
) -> DomainError {
    DomainError::Configuration {
        message: format!(
            "Rerank model artifact length mismatch for {}: expected {}, found {}",
            path.display(),
            manifest.content_length_bytes,
            actual_len
        ),
        repair: Some(format!(
            "Use the artifact documented in src/data/rerank_model_manifest.json for {}.",
            manifest.model_id
        )),
    }
}

fn write_rerank_model_artifact(path: &Path, bytes: &[u8]) -> Result<(), DomainError> {
    ensure_no_model_artifact_symlink_components(path, "model artifact destination")?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    configure_model_artifact_open_no_follow(&mut options);
    let mut file = options
        .open(path)
        .map_err(|error| DomainError::Configuration {
            message: format!(
                "Failed to copy rerank model artifact to {}: {error}",
                path.display()
            ),
            repair: Some("Check model store permissions and free space.".to_string()),
        })?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| DomainError::Configuration {
            message: format!(
                "Failed to write rerank model artifact to {}: {error}",
                path.display()
            ),
            repair: Some("Check model store permissions and free space.".to_string()),
        })
}

fn open_model_artifact_file_for_read_no_follow(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    configure_model_artifact_open_no_follow(&mut options);
    options.open(path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_model_artifact_open_no_follow(options: &mut fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_model_artifact_open_no_follow(_options: &mut fs::OpenOptions) {}

fn ensure_no_model_artifact_symlink_components(
    path: &Path,
    label: &str,
) -> Result<(), DomainError> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(DomainError::Configuration {
                    message: format!(
                        "{label} {} contains symlink component {}",
                        path.display(),
                        current.display()
                    ),
                    repair: Some("Use real, non-symlink model artifact paths.".to_string()),
                });
            }
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(());
            }
            Err(error) => {
                return Err(DomainError::Configuration {
                    message: format!(
                        "Failed to inspect {label} path component {}: {error}",
                        current.display()
                    ),
                    repair: Some("Check model artifact path permissions.".to_string()),
                });
            }
        }
    }
    Ok(())
}

fn resolve_rerank_model_manifest(model_id: &str) -> Result<RerankModelManifest, DomainError> {
    let manifest = bundled_rerank_model_manifest()?;
    if model_id == DEFAULT_RERANK_MODEL_ALIAS || model_id == manifest.model_id {
        Ok(manifest)
    } else {
        Err(DomainError::Usage {
            message: format!(
                "unknown model `{model_id}`; expected `{DEFAULT_EMBEDDING_MODEL_ALIAS}`, `{}`, `{DEFAULT_RERANK_MODEL_ALIAS}`, or `{}`",
                RegisteredModel2Vec::BUILTIN_IDS.join("`, `"),
                manifest.model_id
            ),
            // Every unrecognised id lands here, including embedding requests
            // (GH#89's blink model). Naming the reranker sent embedding users
            // to the wrong model; the message above lists every accepted id.
            repair: Some("ee model fetch --help".to_owned()),
        })
    }
}

fn rerank_model_degradations(
    entries: &[StoredModelRegistryEntry],
    manifest: &RerankModelManifest,
    reranker_registered_count: usize,
    reranker_available_count: usize,
) -> Vec<ModelDegradation> {
    let mut degradations = Vec::new();
    if reranker_registered_count > 0 && reranker_available_count == 0 {
        degradations.push(DEG_RERANK_MODEL_MISSING);
    }
    if entries
        .iter()
        .filter(|entry| entry_is_available_reranker(entry))
        .any(|entry| {
            entry.model_name == manifest.model_id
                && entry
                    .content_hash
                    .as_deref()
                    .is_some_and(|hash| !model_content_hash_matches_manifest(hash, manifest))
        })
    {
        degradations.push(DEG_RERANK_MODEL_CORRUPT);
    }
    degradations
}

fn model_content_hash_matches_manifest(hash: &str, manifest: &RerankModelManifest) -> bool {
    hash.strip_prefix("blake3:")
        .is_some_and(|value| value.eq_ignore_ascii_case(&manifest.hash_blake3))
}

/// Schema id stamped on reranker registry metadata by [`fetch_rerank_model`].
const RERANK_MODEL_REGISTRY_METADATA_SCHEMA: &str = "ee.rerank_model_registry_metadata.v1";

/// Validate a reranker registry row's `metadata_json` against the reranker
/// metadata payload written by [`rerank_model_metadata_json`].
///
/// Reranker metadata intentionally carries no embedding fields (`dimension`,
/// `distanceMetric`, ...), so it must never be validated as an
/// `EmbeddingMetadataRecord` (GH#26).
fn validate_rerank_registry_metadata(input: &str) -> Result<(), String> {
    let value: serde_json::Value = serde_json::from_str(input)
        .map_err(|error| format!("invalid reranker metadata JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "reranker metadata must be a JSON object".to_string())?;
    match object.get("schema").and_then(serde_json::Value::as_str) {
        Some(RERANK_MODEL_REGISTRY_METADATA_SCHEMA) => {}
        Some(schema) => {
            return Err(format!(
                "unexpected reranker metadata schema `{schema}`; expected `{RERANK_MODEL_REGISTRY_METADATA_SCHEMA}`"
            ));
        }
        None => {
            return Err(format!(
                "reranker metadata is missing the `schema` field; expected `{RERANK_MODEL_REGISTRY_METADATA_SCHEMA}`"
            ));
        }
    }
    if !object
        .get("manifest")
        .is_some_and(serde_json::Value::is_object)
    {
        return Err("reranker metadata is missing the `manifest` object".to_string());
    }
    if !object
        .get("storedPath")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|path| !path.is_empty())
    {
        return Err("reranker metadata is missing the `storedPath` field".to_string());
    }
    Ok(())
}

fn rerank_model_metadata_json(
    manifest: &RerankModelManifest,
    stored_path: &Path,
) -> Result<String, DomainError> {
    serde_json::to_string(&serde_json::json!({
        "schema": RERANK_MODEL_REGISTRY_METADATA_SCHEMA,
        "manifest": manifest.data_json(),
        "storedPath": stored_path.to_string_lossy(),
    }))
    .map_err(|error| DomainError::Configuration {
        message: format!("Failed to render rerank model metadata: {error}"),
        repair: Some("Check src/data/rerank_model_manifest.json.".to_string()),
    })
}

fn default_model_store_root() -> Result<PathBuf, DomainError> {
    let home = std::env::var_os("HOME").ok_or_else(|| DomainError::Configuration {
        message: "HOME is not set; cannot resolve the default ee model store.".to_string(),
        repair: Some("Pass a model store through the calling harness or set HOME.".to_string()),
    })?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("ee")
        .join("models"))
}

// ---------------------------------------------------------------------------
// Bundled default embedding model registration (bd-1et0v.3).
//
// ADR 0080 selects `minishlab/potion-multilingual-128M` (256-dimension,
// Apache-2.0, deterministic model2vec static embedder) as the bundled,
// on-by-default local embedding model. This block is the single source of
// truth for that model's registry identity, plus an idempotent registrar so a
// fresh workspace has `registered_model_count >= 1` for the bundled model with
// NO operator action — the discoverability fix the 12 West analyst asked for.
//
// Honesty (epic HARD CONSTRAINT — no silent fallback): the declared entry is
// registered as `Unavailable` until verification succeeds. Automatic
// selection is committed by the index publication tail together with the
// published generation and any completed jobs. Explicit `ee model fetch`
// selects its verified artifacts through the same Model2Vec selector. Both
// retain the row keyed by `(Model2Vec, potion-multilingual-128M, Embedding)`
// and retire competing local embedding selections in that transaction.
// ---------------------------------------------------------------------------

/// Registry id of the bundled default embedding model (ADR 0080).
pub const BUNDLED_EMBEDDING_MODEL_ID: &str = "potion-multilingual-128M";

/// Output dimension of the bundled default embedding model (ADR 0080).
pub const BUNDLED_EMBEDDING_DIMENSION: u32 = 256;

/// Pinned revision of the bundled model2vec artifact (ADR 0080). Mirrors
/// `src/core/index.rs::DEFAULT_MODEL2VEC_REVISION`; a `bundled_revision_matches`
/// test guards against drift. (Follow-up: unify into one exported constant.)
pub const BUNDLED_EMBEDDING_MODEL_REVISION: &str = "a28f4eebecd4dc585034f605e52d414878a0417c";

/// Durable marker for the auto-declared bundled model row.
///
/// This URI is intentionally not a loadable artifact location. The index
/// resolver recognizes it only as part of the byte-exact fresh-workspace
/// declaration sentinel; an available model replaces it with the verified
/// local artifact path.
pub const BUNDLED_EMBEDDING_DECLARATION_SOURCE_URI: &str =
    "ee-bundled-declaration://model2vec/potion-multilingual-128M";

/// Canonical, redaction-safe embedding-metadata record for the bundled model.
///
/// Deterministic by construction: the same ADR-pinned identity always yields a
/// byte-identical record, so callers (registrar, status report, golden tests)
/// share one source of truth. The record is schema-valid by
/// [`EmbeddingMetadataRecord::validate`].
#[must_use]
pub fn bundled_embedding_metadata_record() -> EmbeddingMetadataRecord {
    let mut metadata =
        EmbeddingMetadataRecord::new(BUNDLED_EMBEDDING_DIMENSION, ModelDistanceMetric::Cosine);
    metadata.pooling = EmbeddingPooling::ModelDefault;
    metadata.tokenizer = Some("tokenizer.json".to_owned());
    metadata.model_revision = Some(BUNDLED_EMBEDDING_MODEL_REVISION.to_owned());
    // model2vec is a static distilled embedder: same input → same output.
    metadata.deterministic = true;
    metadata
}

/// Build the declared-but-not-downloaded registry input for the bundled model.
///
/// The `dimension == metadata.dimension` registry invariant is upheld by
/// construction. The index-build path uses its separate verified-artifact
/// constructor when it promotes the row to [`ModelRegistryStatus::Available`].
#[must_use]
pub fn bundled_embedding_declaration_input(workspace_id: &str) -> CreateEmbeddingMetadataInput {
    let metadata = bundled_embedding_metadata_record();
    CreateEmbeddingMetadataInput {
        workspace_id: workspace_id.to_owned(),
        provider: ModelProvider::Model2Vec,
        model_name: BUNDLED_EMBEDDING_MODEL_ID.to_owned(),
        dimension: BUNDLED_EMBEDDING_DIMENSION,
        distance_metric: ModelDistanceMetric::Cosine,
        status: ModelRegistryStatus::Unavailable,
        version: Some(BUNDLED_EMBEDDING_MODEL_REVISION.to_owned()),
        source_uri: Some(BUNDLED_EMBEDDING_DECLARATION_SOURCE_URI.to_owned()),
        content_hash: None,
        metadata,
        last_checked_at: None,
    }
}

/// Return whether `entry` is exactly the declared-but-not-downloaded bundled
/// model row created for a fresh workspace.
///
/// This declaration advertises the default model; it is not an operator
/// selection and must not shadow a verified machine-level model cache. Keep
/// the comparison byte-exact, including the declaration-only source marker,
/// so a stale, extended, or partially populated registry row still fails
/// closed in the workspace resolver.
pub(crate) fn is_bundled_embedding_declaration(entry: &StoredModelRegistryEntry) -> bool {
    let expected = bundled_embedding_declaration_input(&entry.workspace_id);
    let metadata_matches = expected
        .metadata
        .to_canonical_json()
        .ok()
        .is_some_and(|metadata| entry.metadata_json.as_deref() == Some(metadata.as_str()));

    entry.provider == expected.provider
        && entry.model_name == expected.model_name
        && entry.purpose == ModelPurpose::Embedding
        && entry.dimension == Some(expected.dimension)
        && entry.distance_metric == Some(expected.distance_metric)
        && entry.status == expected.status
        && entry.version == expected.version
        && entry.source_uri == expected.source_uri
        && entry.content_hash == expected.content_hash
        && entry.last_checked_at == expected.last_checked_at
        && metadata_matches
}

/// Idempotently register the bundled default embedding model in the registry so
/// a fresh workspace reports `registered_model_count >= 1` out of the box.
///
/// Reconcile by the `(Model2Vec, potion-multilingual-128M, Embedding)` key, so
/// it never duplicates an entry the index-build path already created and never
/// downgrades an existing `Available` entry. Explicitly `Disabled` rows are also
/// preserved. Returns `true` when it inserted a new declared entry, `false`
/// when one already existed and was preserved or reconciled.
///
/// The declared entry is registered `Unavailable` (honest: the artifact may not
/// be downloaded yet); the index-build path flips a fresh registry to
/// `Available` once the model is actually loaded.
///
/// # Errors
///
/// Returns [`DbError`] if the registry lookup or insert fails.
pub fn ensure_bundled_embedding_model_registered(
    db: &DbConnection,
    workspace_id: &str,
) -> Result<bool, DbError> {
    if let Some(existing) = db.find_model_registry_entry(
        workspace_id,
        ModelProvider::Model2Vec,
        BUNDLED_EMBEDDING_MODEL_ID,
        ModelPurpose::Embedding,
    )? {
        if existing.status != ModelRegistryStatus::Unavailable {
            return Ok(false);
        }
    }

    let input = bundled_embedding_declaration_input(workspace_id);
    match db.upsert_embedding_metadata_record(&generate_model_registry_id(), &input)? {
        ModelRegistryUpsertOutcome::Inserted => Ok(true),
        ModelRegistryUpsertOutcome::Updated | ModelRegistryUpsertOutcome::Unchanged => Ok(false),
    }
}

fn generate_model_registry_id() -> String {
    let simple = uuid::Uuid::now_v7().simple().to_string();
    format!("mdl_{}", &simple[..26])
}

fn blake3_hash_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn sha256_hash_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_hex_hash_64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_https_uri(value: &str) -> bool {
    value.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::index::{EmbeddingPosture, EmbeddingVectorCoverage, ReembedEmbeddingSummary};
    use crate::db::{CreateModelRegistryInput, CreateWorkspaceInput};
    use crate::models::model_registry::{
        ModelDistanceMetric, ModelProvider, ModelPurpose, ModelRegistryStatus,
    };
    use crate::models::{
        EMBEDDING_POSTURE_MODE_DETERMINISTIC_HASH, EMBEDDING_POSTURE_MODE_NEURAL_LOCAL,
        EMBEDDING_POSTURE_SCHEMA_V1,
    };
    use std::fs;

    type TestResult = Result<(), String>;

    fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }

    /// An index row in the requested state, with everything else neutral, for the
    /// bd-xivcz readiness cases.
    fn lifecycle_index_row_for_test(
        state: &'static str,
        compatible: Option<bool>,
    ) -> ModelLifecycleIndexRow {
        ModelLifecycleIndexRow {
            index_id: MODEL_LIFECYCLE_INDEX_ID.to_string(),
            kind: "semantic",
            state,
            stored_model_id: None,
            stored_model_revision: None,
            stored_model_hash: None,
            stored_dimension: None,
            stored_distance_metric: None,
            stored_vector_dtype: None,
            last_rebuild_at: None,
            derived_from: Vec::new(),
            dimension_compatibility: ModelLifecycleDimensionCompatibility {
                expected_dimension: None,
                actual_dimension: None,
                index_dimension: None,
                distance_metric: None,
                vector_dtype: None,
                compatible,
                rule: "test_fixture",
                mismatch_reason: None,
                repair: None,
            },
            degraded: Vec::new(),
        }
    }

    /// bd-xivcz. A workspace can have NO available embedding registry row while a
    /// verified machine-level model cache serves retrieval, because the bundled
    /// row is registered `Unavailable` on purpose so it cannot shadow that cache.
    /// Reading the registry alone made this surface answer "no available semantic
    /// embedding model", and that answer propagated into `ee search`'s
    /// `embed_model_unavailable`, the `ee.embedding_posture.v1` fields and
    /// `ee doctor` — three surfaces contradicting retrieval about one fact.
    ///
    /// Observed on the shipped 0.16.0 binary: one workspace reporting
    /// `degradations: [model_registry_no_available_entry]` and readiness
    /// `lexical_fallback` while `ee search` returned `source=hybrid`,
    /// `scoreKind=rrf_fused` with a live semantic score. Moving the model
    /// directory aside flipped `embed_backend` to `hash_fallback` and removed the
    /// semantic arm entirely, which is what proved the neural tier was serving.
    #[test]
    fn cached_default_model_makes_readiness_semantic_without_a_registry_row() -> TestResult {
        let index_row = lifecycle_index_row_for_test("available", Some(true));

        let with_cache = semantic_readiness_from_lifecycle(None, &[], &index_row, true);
        ensure(
            with_cache.state == "available" && with_cache.mode == "semantic",
            format!(
                "a verified cache must read as semantic, got state={} mode={}",
                with_cache.state, with_cache.mode
            ),
        )?;
        // The whole point of the bead: this is the field `ee search`,
        // `ee index status` and `ee doctor` all derive their answer from, so it
        // must not produce a degradation when the model is serving.
        ensure(
            with_cache.semantic_surface_degradation("search").is_none(),
            "a serving semantic tier must raise no surface degradation",
        )?;
        ensure(
            with_cache.selected_model_id.as_deref() == Some(BUNDLED_EMBEDDING_MODEL_ID),
            "readiness should name the model that is actually serving",
        )?;

        // PLANTED NEGATIVE: the same inputs with no cache must still be lexical,
        // and must still say so on the surface. If this arm ever passes as
        // semantic, the fix has stopped discriminating and is reporting
        // availability unconditionally.
        let without_cache = semantic_readiness_from_lifecycle(None, &[], &index_row, false);
        ensure(
            without_cache.state == "lexical_fallback" && without_cache.mode == "lexical_fallback",
            format!(
                "no registry row and no cache must read as lexical, got state={}",
                without_cache.state
            ),
        )?;
        ensure(
            without_cache
                .semantic_surface_degradation("search")
                .is_some(),
            "a genuinely absent model must still degrade the surface",
        )
    }

    /// bd-xivcz. The cache does not override the index: a model that loads cannot
    /// rescue an index that is missing, corrupt, stale for that model, or of a
    /// proven-incompatible dimension. Those must keep reporting lexical fallback,
    /// otherwise the fix would trade one false "available" for another.
    #[test]
    fn cached_default_model_still_defers_to_a_broken_index() -> TestResult {
        for state in ["missing", "corrupt", "stale_index_model"] {
            let row = lifecycle_index_row_for_test(state, Some(true));
            let readiness = semantic_readiness_from_lifecycle(None, &[], &row, true);
            ensure(
                readiness.state == "lexical_fallback",
                format!(
                    "index state {state} must stay lexical, got {}",
                    readiness.state
                ),
            )?;
            // And through the ESTABLISHED path, with the same code as before.
            // An earlier revision of this fix composed its own lexical answer
            // here and carried the index row's degraded entries, which changed
            // the surface code from embed_model_unavailable to an index code and
            // reddened lifecycle_surface_degradation_reports_lexical_only_readiness.
            // Caught on a worker that turned out to have a model cache, so the
            // new branch was live there. Asserting the code, not just the state,
            // is what stops that recurring.
            let degradation = readiness
                .semantic_surface_degradation("search")
                .ok_or_else(|| format!("index state {state} must still degrade the surface"))?;
            ensure(
                degradation.code == "embed_model_unavailable",
                format!(
                    "index state {state} must keep the established code, got {}",
                    degradation.code
                ),
            )?;
        }
        let mismatched = lifecycle_index_row_for_test("available", Some(false));
        let readiness = semantic_readiness_from_lifecycle(None, &[], &mismatched, true);
        ensure(
            readiness.state == "lexical_fallback",
            format!(
                "a proven dimension mismatch must stay lexical, got {}",
                readiness.state
            ),
        )
    }

    #[test]
    fn rerank_registry_metadata_round_trips_through_validator() -> TestResult {
        let manifest = bundled_rerank_model_manifest()
            .map_err(|error| format!("bundled manifest: {error:?}"))?;
        let metadata = rerank_model_metadata_json(&manifest, Path::new("/tmp/rerank.bin"))
            .map_err(|error| format!("metadata json: {error:?}"))?;
        validate_rerank_registry_metadata(&metadata)
            .map_err(|error| format!("fetch-written reranker metadata must validate: {error}"))
    }

    #[test]
    fn rerank_registry_metadata_validator_rejects_malformed_payloads() -> TestResult {
        ensure(
            validate_rerank_registry_metadata("not json")
                .is_err_and(|error| error.contains("invalid reranker metadata JSON")),
            "non-JSON input should be rejected",
        )?;
        ensure(
            validate_rerank_registry_metadata("[]").is_err(),
            "non-object input should be rejected",
        )?;
        ensure(
            validate_rerank_registry_metadata(
                &serde_json::json!({
                    "schema": "ee.embedding_metadata.v1",
                    "manifest": {},
                    "storedPath": "/x",
                })
                .to_string(),
            )
            .is_err_and(|error| error.contains("unexpected reranker metadata schema")),
            "wrong schema id should be rejected",
        )?;
        ensure(
            validate_rerank_registry_metadata(
                &serde_json::json!({
                    "schema": RERANK_MODEL_REGISTRY_METADATA_SCHEMA,
                    "storedPath": "/x",
                })
                .to_string(),
            )
            .is_err_and(|error| error.contains("missing the `manifest` object")),
            "missing manifest should be rejected",
        )?;
        ensure(
            validate_rerank_registry_metadata(
                &serde_json::json!({
                    "schema": RERANK_MODEL_REGISTRY_METADATA_SCHEMA,
                    "manifest": {},
                    "storedPath": "",
                })
                .to_string(),
            )
            .is_err_and(|error| error.contains("missing the `storedPath` field")),
            "empty storedPath should be rejected",
        )?;
        Ok(())
    }

    fn fresh_db_for_workspace(workspace_path: &Path) -> Result<(PathBuf, String), String> {
        fresh_db_for_workspace_in_store(workspace_path, ".ee")
    }

    fn fresh_db_for_workspace_in_store(
        workspace_path: &Path,
        store_dir: &str,
    ) -> Result<(PathBuf, String), String> {
        fs::create_dir_all(workspace_path.join(store_dir))
            .map_err(|error| format!("create .ee: {error}"))?;
        let database_path = workspace_path.join(store_dir).join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| format!("open db: {error}"))?;
        connection
            .migrate()
            .map_err(|error| format!("migrate: {error}"))?;
        let workspace_id = "wsp_01HQ3K5Z00000000000000WORK".to_string();
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: workspace_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned()),
                },
            )
            .map_err(|error| format!("insert workspace: {error}"))?;
        Ok((database_path, workspace_id))
    }

    /// Planted negative for the registry id contract (bd-1eeyw): the
    /// post-migration CHECK (`id GLOB 'mdl_*'` and `length(id) = 30`) must
    /// reject non-canonical ids at the database boundary. This is the exact
    /// constraint that silently broke the ensure_bundled fixtures when their
    /// hand-rolled short ids predated the migration; it now fails loudly and
    /// guards every future fixture id in this module.
    #[test]
    fn registry_insert_rejects_non_canonical_model_ids() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        for invalid_id in ["mdl_planted_invalid", "not_mdl_0000000000000000000000"] {
            let result = insert_registry_entry(
                &database_path,
                &workspace_id,
                invalid_id,
                ModelProvider::Model2Vec,
                BUNDLED_EMBEDDING_MODEL_ID,
                ModelRegistryStatus::Unavailable,
            );
            let error = match result {
                Ok(()) => {
                    return Err(format!(
                        "registry insert must reject non-canonical id `{invalid_id}`"
                    ));
                }
                Err(error) => error,
            };
            ensure(
                error.contains("CHECK"),
                format!("rejection for `{invalid_id}` must come from the id CHECK: {error}"),
            )?;
        }
        Ok(())
    }

    fn insert_registry_entry(
        database_path: &Path,
        workspace_id: &str,
        id: &str,
        provider: ModelProvider,
        name: &str,
        status: ModelRegistryStatus,
    ) -> TestResult {
        insert_registry_entry_with_dimension(
            database_path,
            workspace_id,
            id,
            provider,
            name,
            status,
            384,
        )
    }

    fn insert_registry_entry_with_dimension(
        database_path: &Path,
        workspace_id: &str,
        id: &str,
        provider: ModelProvider,
        name: &str,
        status: ModelRegistryStatus,
        dimension: u32,
    ) -> TestResult {
        let connection = DbConnection::open_file(database_path)
            .map_err(|error| format!("reopen db: {error}"))?;
        connection
            .insert_model_registry_entry(
                id,
                &CreateModelRegistryInput {
                    workspace_id: workspace_id.to_string(),
                    provider,
                    model_name: name.to_string(),
                    purpose: ModelPurpose::Embedding,
                    dimension: Some(dimension),
                    distance_metric: Some(ModelDistanceMetric::Cosine),
                    status,
                    version: Some("v1".to_string()),
                    source_uri: None,
                    content_hash: None,
                    metadata_json: None,
                    last_checked_at: None,
                },
            )
            .map_err(|error| format!("insert registry entry: {error}"))
    }

    #[test]
    fn bundled_descriptor_is_canonical_and_valid() -> TestResult {
        let metadata = bundled_embedding_metadata_record();
        ensure(
            metadata.dimension == BUNDLED_EMBEDDING_DIMENSION && metadata.dimension == 256,
            "bundled dimension is the ADR-pinned 256",
        )?;
        ensure(
            metadata.distance_metric == ModelDistanceMetric::Cosine,
            "bundled distance metric is cosine",
        )?;
        ensure(
            metadata.pooling == EmbeddingPooling::ModelDefault,
            "bundled pooling is model_default",
        )?;
        ensure(metadata.deterministic, "model2vec is deterministic")?;
        ensure(
            metadata.model_revision.as_deref() == Some(BUNDLED_EMBEDDING_MODEL_REVISION),
            "bundled record carries the pinned revision",
        )?;
        // The canonical record must be durably storable.
        metadata
            .validate()
            .map_err(|error| format!("bundled metadata must be schema-valid: {error}"))
    }

    #[test]
    fn bundled_revision_is_the_adr_pinned_artifact() -> TestResult {
        // Drift guard: ADR 0080 pins this revision; it mirrors
        // index.rs::DEFAULT_MODEL2VEC_REVISION. A bump must touch both.
        ensure(
            BUNDLED_EMBEDDING_MODEL_REVISION == "a28f4eebecd4dc585034f605e52d414878a0417c",
            "bundled revision matches ADR 0080",
        )?;
        ensure(
            BUNDLED_EMBEDDING_MODEL_ID == "potion-multilingual-128M",
            "bundled model id matches ADR 0080",
        )
    }

    #[test]
    fn bundled_declaration_input_upholds_invariants() -> TestResult {
        let input = bundled_embedding_declaration_input("wsp_x");
        ensure(
            input.dimension == input.metadata.dimension,
            "registry dimension must equal metadata dimension (db invariant)",
        )?;
        ensure(
            input.provider == ModelProvider::Model2Vec,
            "bundled provider is model2vec",
        )?;
        ensure(
            input.model_name == BUNDLED_EMBEDDING_MODEL_ID,
            "bundled model name is the ADR id",
        )?;
        ensure(
            input.status == ModelRegistryStatus::Unavailable,
            "declaration is honestly unavailable",
        )?;
        ensure(
            input.source_uri.as_deref() == Some(BUNDLED_EMBEDDING_DECLARATION_SOURCE_URI),
            "source uri carries the durable bundled-declaration marker",
        )
    }

    #[test]
    fn bundled_declaration_requires_exact_marker_and_canonical_metadata() -> TestResult {
        let input = bundled_embedding_declaration_input("wsp_x");
        let mut entry = StoredModelRegistryEntry {
            id: "mdl_01HQ3K5Z000000000000000099".to_owned(),
            workspace_id: input.workspace_id.clone(),
            provider: input.provider,
            model_name: input.model_name.clone(),
            purpose: ModelPurpose::Embedding,
            dimension: Some(input.dimension),
            distance_metric: Some(input.distance_metric),
            status: input.status,
            version: input.version.clone(),
            source_uri: input.source_uri.clone(),
            content_hash: input.content_hash.clone(),
            metadata_json: Some(
                input
                    .metadata
                    .to_canonical_json()
                    .map_err(|error| error.to_string())?,
            ),
            created_at: "2026-08-23T00:00:00Z".to_owned(),
            updated_at: "2026-08-23T00:00:00Z".to_owned(),
            last_checked_at: input.last_checked_at.clone(),
        };
        ensure(
            is_bundled_embedding_declaration(&entry),
            "the canonical auto-declaration must match",
        )?;

        entry.source_uri = Some(format!(
            "frankensearch://{}/{}",
            ModelProvider::Model2Vec.as_str(),
            BUNDLED_EMBEDDING_MODEL_ID
        ));
        ensure(
            !is_bundled_embedding_declaration(&entry),
            "a generic model source must not impersonate the declaration marker",
        )?;

        entry.source_uri = input.source_uri;
        let mut metadata = serde_json::from_str::<serde_json::Value>(
            entry
                .metadata_json
                .as_deref()
                .ok_or("canonical declaration metadata must exist")?,
        )
        .map_err(|error| error.to_string())?;
        metadata
            .as_object_mut()
            .ok_or("canonical declaration metadata must be an object")?
            .insert("operatorOverride".to_owned(), serde_json::json!(true));
        entry.metadata_json =
            Some(serde_json::to_string(&metadata).map_err(|error| error.to_string())?);
        ensure(
            !is_bundled_embedding_declaration(&entry),
            "unknown metadata must not receive the declaration exemption",
        )
    }

    #[test]
    fn ensure_bundled_registers_once_and_is_idempotent() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| format!("open db: {error}"))?;

        // Fresh workspace: registers exactly one declared bundled entry.
        let inserted = ensure_bundled_embedding_model_registered(&connection, &workspace_id)
            .map_err(|error| format!("first ensure: {error}"))?;
        ensure(inserted, "first call registers the bundled model")?;

        let records = connection
            .list_embedding_metadata_records(&workspace_id)
            .map_err(|error| format!("list records: {error}"))?;
        ensure(
            records.len() == 1,
            format!(
                "registered_model_count >= 1 out of the box, got {}",
                records.len()
            ),
        )?;

        let entry = connection
            .find_model_registry_entry(
                &workspace_id,
                ModelProvider::Model2Vec,
                BUNDLED_EMBEDDING_MODEL_ID,
                ModelPurpose::Embedding,
            )
            .map_err(|error| format!("find: {error}"))?
            .ok_or("bundled entry must exist after ensure")?;
        ensure(
            entry.status == ModelRegistryStatus::Unavailable,
            "declared entry is honestly Unavailable until downloaded",
        )?;

        // Idempotent: a second call inserts nothing and does not duplicate.
        let again = ensure_bundled_embedding_model_registered(&connection, &workspace_id)
            .map_err(|error| format!("second ensure: {error}"))?;
        ensure(!again, "second call is a no-op")?;
        let after = connection
            .list_embedding_metadata_records(&workspace_id)
            .map_err(|error| format!("list after: {error}"))?;
        ensure(after.len() == 1, "no duplicate bundled entry")
    }

    #[test]
    fn ensure_bundled_does_not_downgrade_an_available_entry() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;

        // Simulate the index-build path having already registered the model
        // Available (the real artifact is loaded).
        insert_registry_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000090",
            ModelProvider::Model2Vec,
            BUNDLED_EMBEDDING_MODEL_ID,
            ModelRegistryStatus::Available,
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| format!("open db: {error}"))?;
        let inserted = ensure_bundled_embedding_model_registered(&connection, &workspace_id)
            .map_err(|error| format!("ensure: {error}"))?;
        ensure(!inserted, "ensure is a no-op when an entry already exists")?;

        let entry = connection
            .find_model_registry_entry(
                &workspace_id,
                ModelProvider::Model2Vec,
                BUNDLED_EMBEDDING_MODEL_ID,
                ModelPurpose::Embedding,
            )
            .map_err(|error| format!("find: {error}"))?
            .ok_or("entry must still exist")?;
        ensure(
            entry.status == ModelRegistryStatus::Available,
            "ensure must never downgrade an existing Available entry",
        )
    }

    #[test]
    fn ensure_bundled_reconciles_stale_unavailable_entry() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;

        insert_embedding_metadata_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000091",
            ModelProvider::Model2Vec,
            BUNDLED_EMBEDDING_MODEL_ID,
            ModelRegistryStatus::Unavailable,
            128,
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| format!("open db: {error}"))?;
        let inserted = ensure_bundled_embedding_model_registered(&connection, &workspace_id)
            .map_err(|error| format!("ensure: {error}"))?;
        ensure(
            !inserted,
            "stale declared row is reconciled in place, not reinserted",
        )?;

        let entry = connection
            .find_model_registry_entry(
                &workspace_id,
                ModelProvider::Model2Vec,
                BUNDLED_EMBEDDING_MODEL_ID,
                ModelPurpose::Embedding,
            )
            .map_err(|error| format!("find: {error}"))?
            .ok_or("bundled entry must still exist")?;
        ensure(
            entry.id == "mdl_01HQ3K5Z000000000000000091",
            "reconcile keeps stable registry id",
        )?;
        ensure(
            entry.status == ModelRegistryStatus::Unavailable,
            "declared row remains honestly unavailable",
        )?;
        ensure(
            entry.dimension == Some(BUNDLED_EMBEDDING_DIMENSION),
            "stale dimension is reconciled to bundled dimension",
        )?;
        ensure(
            entry.version.as_deref() == Some(BUNDLED_EMBEDDING_MODEL_REVISION),
            "stale revision is reconciled to bundled revision",
        )?;
        ensure(
            entry
                .source_uri
                .as_deref()
                .is_some_and(|uri| uri.contains(BUNDLED_EMBEDDING_MODEL_ID)),
            "source uri is reconciled to bundled source",
        )?;

        let metadata = connection
            .get_embedding_metadata_record(&entry.id)
            .map_err(|error| format!("get metadata: {error}"))?
            .ok_or("bundled metadata must parse after reconcile")?;
        ensure(
            metadata.metadata.dimension == BUNDLED_EMBEDDING_DIMENSION,
            "parsed metadata dimension is reconciled",
        )?;
        ensure(
            metadata.metadata.model_revision.as_deref() == Some(BUNDLED_EMBEDDING_MODEL_REVISION),
            "parsed metadata revision is reconciled",
        )?;
        let records = connection
            .list_embedding_metadata_records(&workspace_id)
            .map_err(|error| format!("list records: {error}"))?;
        ensure(records.len() == 1, "reconcile must not duplicate rows")
    }

    #[test]
    fn ensure_bundled_preserves_disabled_entry() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;

        insert_embedding_metadata_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000092",
            ModelProvider::Model2Vec,
            BUNDLED_EMBEDDING_MODEL_ID,
            ModelRegistryStatus::Disabled,
            128,
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| format!("open db: {error}"))?;
        let inserted = ensure_bundled_embedding_model_registered(&connection, &workspace_id)
            .map_err(|error| format!("ensure: {error}"))?;
        ensure(!inserted, "disabled row is preserved")?;

        let entry = connection
            .find_model_registry_entry(
                &workspace_id,
                ModelProvider::Model2Vec,
                BUNDLED_EMBEDDING_MODEL_ID,
                ModelPurpose::Embedding,
            )
            .map_err(|error| format!("find: {error}"))?
            .ok_or("disabled entry must still exist")?;
        ensure(
            entry.status == ModelRegistryStatus::Disabled,
            "status/list declaration must not silently re-enable a disabled model",
        )?;
        ensure(
            entry.dimension == Some(128),
            "disabled entry metadata is not silently mutated",
        )
    }

    fn insert_embedding_metadata_entry(
        database_path: &Path,
        workspace_id: &str,
        id: &str,
        provider: ModelProvider,
        name: &str,
        status: ModelRegistryStatus,
    ) -> TestResult {
        insert_embedding_metadata_entry_with_dimension(
            database_path,
            workspace_id,
            id,
            provider,
            name,
            status,
            384,
        )
    }

    fn insert_embedding_metadata_entry_with_dimension(
        database_path: &Path,
        workspace_id: &str,
        id: &str,
        provider: ModelProvider,
        name: &str,
        status: ModelRegistryStatus,
        dimension: u32,
    ) -> TestResult {
        let connection = DbConnection::open_file(database_path)
            .map_err(|error| format!("reopen db: {error}"))?;
        let mut metadata = EmbeddingMetadataRecord::new(dimension, ModelDistanceMetric::Cosine);
        metadata.deterministic = matches!(provider, ModelProvider::Hash | ModelProvider::Model2Vec);
        connection
            .insert_embedding_metadata_record(
                id,
                &CreateEmbeddingMetadataInput {
                    workspace_id: workspace_id.to_string(),
                    provider,
                    model_name: name.to_string(),
                    dimension,
                    distance_metric: ModelDistanceMetric::Cosine,
                    status,
                    version: Some("v1".to_string()),
                    source_uri: None,
                    content_hash: None,
                    metadata,
                    last_checked_at: None,
                },
            )
            .map_err(|error| format!("insert embedding metadata entry: {error}"))
    }

    fn insert_reranker_entry(
        database_path: &Path,
        workspace_id: &str,
        id: &str,
        name: &str,
        status: ModelRegistryStatus,
    ) -> TestResult {
        let connection = DbConnection::open_file(database_path)
            .map_err(|error| format!("reopen db: {error}"))?;
        connection
            .insert_model_registry_entry(
                id,
                &CreateModelRegistryInput {
                    workspace_id: workspace_id.to_string(),
                    provider: ModelProvider::FastEmbed,
                    model_name: name.to_string(),
                    purpose: ModelPurpose::Reranker,
                    dimension: None,
                    distance_metric: None,
                    status,
                    version: Some("v1".to_string()),
                    source_uri: None,
                    content_hash: None,
                    metadata_json: None,
                    last_checked_at: None,
                },
            )
            .map_err(|error| format!("insert registry entry: {error}"))
    }

    fn write_index_metadata(workspace_path: &Path, source_generation: u64) -> TestResult {
        let index_dir = workspace_path.join(".ee").join("index");
        fs::create_dir_all(&index_dir).map_err(|error| format!("create index dir: {error}"))?;
        write_empty_lifecycle_index_tiers(&index_dir, "hash-128", 128)?;
        fs::write(
            index_dir.join("meta.json"),
            serde_json::json!({
                "schema": crate::core::index::INDEX_METADATA_SCHEMA_V2,
                "sourceGeneration": source_generation,
                "corpusRevision": crate::core::index::expected_index_corpus_revision().as_str(),
                "evidenceSecurityPolicyEpoch": crate::db::EVIDENCE_SECURITY_POLICY_EPOCH,
                "documentCount": 0,
                "documentCounts": {
                    "memories": 0,
                    "sessions": 0,
                    "artifacts": 0,
                    "rules": 0,
                    "evidence": 0
                },
                "tierDocumentCounts": {
                    "fast": 0,
                    "quality": null,
                    "lexical": cfg!(feature = "lexical-bm25").then_some(0)
                },
                "lastRebuildAt": "2026-01-01T00:00:00Z",
                "storedDimension": 128,
                "storedDistanceMetric": "cosine",
                "storedVectorDtype": "f32"
            })
            .to_string(),
        )
        .map_err(|error| format!("write index metadata: {error}"))
    }

    fn write_empty_lifecycle_index_tiers(
        index_dir: &Path,
        model_id: &str,
        dimension: usize,
    ) -> TestResult {
        frankensearch::VectorIndex::create(&index_dir.join("vector.fast.idx"), model_id, dimension)
            .and_then(|writer| writer.finish())
            .map_err(|error| format!("write empty fast fixture tier: {error}"))?;
        #[cfg(feature = "lexical-bm25")]
        {
            let lexical_path = index_dir.join("lexical");
            crate::core::run_cli_future(async move {
                use crate::search::LexicalWrite;
                let cx = asupersync::Cx::current()
                    .ok_or_else(|| "fixture runtime context missing".to_owned())?;
                let lexical = crate::search::create_lexical_index(&lexical_path)
                    .map_err(|error| format!("create empty lexical fixture tier: {error}"))?;
                lexical
                    .commit(&cx)
                    .await
                    .map_err(|error| format!("commit empty lexical fixture tier: {error}"))
            })
            .map_err(|error| format!("fixture runtime: {error}"))??;
        }
        Ok(())
    }

    fn lifecycle_report_with_fixture_selection(
        workspace_path: &Path,
        database_path: &Path,
        connection: Option<&DbConnection>,
        model_id: &str,
    ) -> Result<ModelLifecycleReport, DomainError> {
        build_model_lifecycle_report_for_workspace_with_selection(
            workspace_path,
            Some(database_path),
            connection,
            |_, _| Ok((Some(model_id.to_owned()), false)),
            None,
        )
    }

    /// Observation-only fixture: the same identity reaches the index status
    /// compatibility check and lifecycle rendering; no process state changes.
    struct LifecycleFixtureEmbedder(&'static str);

    impl crate::search::Embedder for LifecycleFixtureEmbedder {
        fn embed<'a>(
            &'a self,
            _cx: &'a asupersync::Cx,
            text: &'a str,
        ) -> frankensearch::SearchFuture<'a, Vec<f32>> {
            Box::pin(async move { Ok(crate::search::HashEmbedder::default_384().embed_sync(text)) })
        }

        fn dimension(&self) -> usize {
            384
        }

        fn id(&self) -> &str {
            self.0
        }

        fn model_name(&self) -> &str {
            self.0
        }

        fn is_semantic(&self) -> bool {
            false
        }

        fn category(&self) -> frankensearch::ModelCategory {
            frankensearch::ModelCategory::HashEmbedder
        }
    }

    fn status_report_with_fixture_selection(
        workspace_path: &Path,
        model_id: &str,
    ) -> Result<ModelStatusReport, DomainError> {
        build_model_status_report_with_posture(
            &ModelStatusOptions {
                workspace_path,
                database_path: None,
            },
            |connection, _, _| {
                let selected = connection
                    .get_model_registry_entry(model_id)?
                    .expect("fixture selection must name its persisted registry row");
                let dimension = selected.dimension.expect("fixture embedding dimension");
                let mut posture = fixture_embedding_posture(
                    selected.provider != ModelProvider::Hash,
                    "registry_observed",
                    &selected.model_name,
                    dimension as usize,
                );
                posture.selected_registry_model =
                    Some(crate::core::index::EmbeddingPostureRegistryModel {
                        id: selected.id,
                        provider: selected.provider.as_str().to_owned(),
                        model_name: selected.model_name,
                        status: selected.status.as_str().to_owned(),
                        dimension,
                        deterministic: true,
                    });
                Ok((posture, false))
            },
        )
    }

    fn empty_reranker_status() -> ModelStatusReranker {
        let manifest =
            bundled_rerank_model_manifest().expect("bundled rerank model manifest should parse");
        ModelStatusReranker {
            registered_count: 0,
            available_count: 0,
            available_model_ids: Vec::new(),
            selected_registry_entry: None,
            manifest,
            fetch_command: format!("ee model fetch {DEFAULT_RERANK_MODEL_ALIAS}"),
        }
    }

    fn fixture_embedding_posture(
        semantic: bool,
        source: &str,
        fast_model_id: &str,
        fast_dimension: usize,
    ) -> EmbeddingPosture {
        EmbeddingPosture {
            schema: EMBEDDING_POSTURE_SCHEMA_V1,
            mode: if semantic {
                EMBEDDING_POSTURE_MODE_NEURAL_LOCAL
            } else {
                EMBEDDING_POSTURE_MODE_DETERMINISTIC_HASH
            },
            semantic,
            source: source.to_owned(),
            fast_model_id: fast_model_id.to_owned(),
            fast_dimension,
            quality_model_id: None,
            quality_dimension: None,
            deterministic: true,
            registered_model_count: usize::from(semantic),
            available_model_count: usize::from(semantic),
            selected_registry_model: None,
            vector_coverage: EmbeddingVectorCoverage::new(0, 0),
        }
    }

    fn fixture_model_lifecycle_report(workspace_path: &Path) -> ModelLifecycleReport {
        let generated_at = "2026-06-14T00:00:00Z".to_string();
        ModelLifecycleReport {
            generated_at: generated_at.clone(),
            workspace_fingerprint: workspace_fingerprint(workspace_path),
            semantic_readiness: ModelLifecycleSemanticReadiness {
                state: "lexical_fallback",
                mode: "lexical_fallback",
                selected_model_id: None,
                selected_index_id: Some(MODEL_LIFECYCLE_INDEX_ID.to_string()),
                dimension_compatibility: lexical_dimension_compatibility(
                    Some("unit fixture has no available semantic embedding model"),
                    None,
                ),
                degraded: Vec::new(),
            },
            models: vec![hash_fallback_lifecycle_row(&generated_at)],
            indexes: vec![ModelLifecycleIndexRow {
                index_id: MODEL_LIFECYCLE_INDEX_ID.to_string(),
                kind: "lexical",
                state: "lexical_fallback",
                stored_model_id: None,
                stored_model_revision: None,
                stored_model_hash: None,
                stored_dimension: None,
                stored_distance_metric: None,
                stored_vector_dtype: None,
                last_rebuild_at: None,
                derived_from: vec![".ee/ee.db".to_string()],
                dimension_compatibility: lexical_dimension_compatibility(
                    Some("lexical index has no semantic vector dimension"),
                    None,
                ),
                degraded: Vec::new(),
            }],
            degraded: Vec::new(),
        }
    }

    fn model_entry_with_source(source_uri: &str) -> ModelRegistryEntryView {
        ModelRegistryEntryView {
            id: "mdl_output_redaction".to_owned(),
            provider: "model2vec".to_owned(),
            model_name: "private-model".to_owned(),
            purpose: "embedding".to_owned(),
            status: "available".to_owned(),
            dimension: Some(384),
            distance_metric: Some("cosine".to_owned()),
            version: Some("v1".to_owned()),
            source_uri: Some(source_uri.to_owned()),
            content_hash: None,
            created_at: "2026-05-17T00:00:00Z".to_owned(),
            updated_at: "2026-05-17T00:01:00Z".to_owned(),
            last_checked_at: None,
        }
    }

    fn make_workspace() -> Result<(tempfile::TempDir, PathBuf), String> {
        let temp = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
        let workspace_path = temp
            .path()
            .canonicalize()
            .map_err(|error| format!("canonicalize: {error}"))?;
        Ok((temp, workspace_path))
    }

    fn manifest_for_artifact(bytes: &[u8]) -> Result<RerankModelManifest, String> {
        let mut manifest =
            bundled_rerank_model_manifest().map_err(|error| error.message().to_owned())?;
        manifest.content_length_bytes =
            u64::try_from(bytes.len()).map_err(|error| error.to_string())?;
        manifest.hash_blake3 = blake3_hash_hex(bytes);
        manifest.hash_sha256 = sha256_hash_hex(bytes);
        Ok(manifest)
    }

    #[test]
    fn rerank_model_artifact_read_rejects_length_mismatch_before_hashing() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
        let path = temp.path().join("rerank-default-v1.tar.zst");
        fs::write(&path, b"too long").map_err(|error| format!("write model artifact: {error}"))?;
        let manifest = manifest_for_artifact(b"short")?;

        let error = read_verified_rerank_model_artifact(&path, &manifest, "rerank model artifact")
            .expect_err("length-mismatched model artifact should be rejected");

        ensure(
            error.message().contains("length mismatch"),
            "length mismatch error",
        )
    }

    #[cfg(unix)]
    #[test]
    fn rerank_model_artifact_read_rejects_symlinked_source() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
        let real_path = temp.path().join("real.tar.zst");
        let linked_path = temp.path().join("linked.tar.zst");
        fs::write(&real_path, b"model bytes")
            .map_err(|error| format!("write model artifact: {error}"))?;
        std::os::unix::fs::symlink(&real_path, &linked_path)
            .map_err(|error| format!("symlink model artifact: {error}"))?;
        let manifest = manifest_for_artifact(b"model bytes")?;

        let error =
            read_verified_rerank_model_artifact(&linked_path, &manifest, "rerank model artifact")
                .expect_err("symlinked model artifact source should be rejected");

        ensure(
            error.message().contains("symlink component"),
            "symlinked model source error",
        )
    }

    #[cfg(unix)]
    #[test]
    fn rerank_model_artifact_write_rejects_existing_symlink_destination() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
        let real_path = temp.path().join("real.tar.zst");
        let linked_path = temp.path().join("linked.tar.zst");
        fs::write(&real_path, b"outside")
            .map_err(|error| format!("write existing artifact: {error}"))?;
        std::os::unix::fs::symlink(&real_path, &linked_path)
            .map_err(|error| format!("symlink destination: {error}"))?;

        let error = write_rerank_model_artifact(&linked_path, b"model bytes")
            .expect_err("symlinked model destination should be rejected");

        ensure(
            error.message().contains("symlink component"),
            "symlinked model destination error",
        )?;
        ensure(
            fs::read(&real_path).map_err(|error| error.to_string())? == b"outside",
            "symlink destination target must remain unchanged",
        )
    }

    #[test]
    fn status_vector_coverage_uses_the_addressed_store_index() -> TestResult {
        for store_dir in [".ee", ".ee-campaign", "alternate/.ee"] {
            let (_temp, workspace_path) = make_workspace()?;
            let (database_path, workspace_id) =
                fresh_db_for_workspace_in_store(&workspace_path, store_dir)?;
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            let memory_id = crate::models::MemoryId::from_uuid(uuid::Uuid::from_u128(0x71));
            connection
                .insert_memory(
                    &memory_id.to_string(),
                    &crate::db::CreateMemoryInput {
                        workspace_id,
                        level: "semantic".to_owned(),
                        kind: "fact".to_owned(),
                        content: "Selected store memory for vector coverage".to_owned(),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.6,
                        importance: 0.7,
                        provenance_uri: None,
                        trust_class: "agent_validated".to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;

            let selected_index = workspace_path.join(store_dir).join("index");
            let default_index = workspace_path.join(".ee/index");
            let mut indexes = vec![(selected_index, 1)];
            if store_dir != ".ee" {
                indexes.push((default_index.clone(), 2));
            }
            for (index, records) in indexes {
                fs::create_dir_all(&index).map_err(|error| error.to_string())?;
                let mut writer = frankensearch::VectorIndex::create(
                    &index.join("vector.fast.idx"),
                    "hash-128",
                    128,
                )
                .map_err(|error| error.to_string())?;
                let mut vector = [0.0_f32; 128];
                vector[0] = 1.0;
                for record in 0..records {
                    writer
                        .write_record(&format!("coverage-{record}"), &vector)
                        .map_err(|error| error.to_string())?;
                }
                writer.finish().map_err(|error| error.to_string())?;
            }
            let default_bytes = fs::read(default_index.join("vector.fast.idx"))
                .map_err(|error| error.to_string())?;

            let report = build_model_status_report(&ModelStatusOptions {
                workspace_path: &workspace_path,
                database_path: Some(&database_path),
            })
            .map_err(|error| error.message())?;
            assert_eq!(
                report.active.posture.vector_coverage.embedded, 1,
                "{store_dir}"
            );
            assert_eq!(
                report.active.posture.vector_coverage.total, 1,
                "{store_dir}"
            );
            assert_eq!(
                fs::read(default_index.join("vector.fast.idx"))
                    .map_err(|error| error.to_string())?,
                default_bytes,
                "model status must not change the unrelated published vectors"
            );
        }
        Ok(())
    }

    #[test]
    fn status_preserves_database_not_found_error() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;

        let error = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .expect_err("missing database should return a storage error");

        ensure(
            error.message().contains("Database not found"),
            "missing database error",
        )
    }

    #[test]
    fn status_rejects_non_regular_database_path() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let database_path = workspace_path.join(".ee").join(DEFAULT_DB_FILE);
        fs::create_dir_all(&database_path).map_err(|error| format!("create db dir: {error}"))?;

        let error = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .expect_err("directory database path should be rejected");

        ensure(
            error.message().contains("not a regular file"),
            "non-regular database error",
        )
    }

    #[cfg(unix)]
    #[test]
    fn list_rejects_symlinked_database_path() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        fs::create_dir_all(workspace_path.join(".ee"))
            .map_err(|error| format!("create .ee: {error}"))?;
        let outside = workspace_path.join("outside-ee.db");
        fs::write(&outside, b"not sqlite").map_err(|error| format!("write outside db: {error}"))?;
        std::os::unix::fs::symlink(&outside, workspace_path.join(".ee").join(DEFAULT_DB_FILE))
            .map_err(|error| format!("symlink db: {error}"))?;

        let error = build_model_list_report(&ModelListOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .expect_err("symlinked database path should be rejected");

        ensure(
            error.message().contains("symlink component"),
            "symlinked database error",
        )
    }

    #[cfg(unix)]
    #[test]
    fn status_rejects_database_under_symlinked_parent() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
        let workspace_path = temp
            .path()
            .join("workspace")
            .canonicalize()
            .unwrap_or_else(|_| temp.path().join("workspace"));
        fs::create_dir_all(&workspace_path)
            .map_err(|error| format!("create workspace: {error}"))?;
        let real_ee = temp.path().join("real-ee");
        fs::create_dir_all(&real_ee).map_err(|error| format!("create real-ee: {error}"))?;
        fs::write(real_ee.join(DEFAULT_DB_FILE), b"not sqlite")
            .map_err(|error| format!("write real db: {error}"))?;
        std::os::unix::fs::symlink(&real_ee, workspace_path.join(".ee"))
            .map_err(|error| format!("symlink .ee: {error}"))?;
        let workspace_path = workspace_path
            .canonicalize()
            .map_err(|error| format!("canonicalize workspace: {error}"))?;

        let error = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .expect_err("database under symlinked parent should be rejected");

        ensure(
            error.message().contains("symlink component"),
            "symlinked database parent error",
        )
    }

    /// The status source string is a bijection over the shared embedder
    /// stack's (semantic, pending) state. That stack is PROCESS-GLOBAL and
    /// its pending -> failed-fallback transition can fire at any moment of a
    /// full-suite run (any concurrently running test may trigger the lazy
    /// model2vec load), so pinning one side of the transition is flaky by
    /// construction — a full-lib run observed both status tests failing in
    /// opposite directions (bd-1eeyw). Read the state around the report and
    /// assert the EXACT mapped source for whichever stable state was
    /// observed; retry the narrow mid-build transition window boundedly.
    fn stable_status_report_with_expected_source(
        workspace_path: &Path,
    ) -> Result<(ModelStatusReport, &'static str), String> {
        for _ in 0..3 {
            let stack = crate::core::index::default_search_embedder_stack();
            let before_pending =
                crate::core::index::embedder_reports_pending_model2vec_download(stack.fast());
            let before_semantic = stack.fast().is_semantic()
                || stack
                    .quality()
                    .is_some_and(|embedder| embedder.is_semantic());
            let report = build_model_status_report(&ModelStatusOptions {
                workspace_path,
                database_path: None,
            })
            .map_err(|error| format!("status: {error:?}"))?;
            let stack_after = crate::core::index::default_search_embedder_stack();
            let after_pending =
                crate::core::index::embedder_reports_pending_model2vec_download(stack_after.fast());
            let after_semantic = stack_after.fast().is_semantic()
                || stack_after
                    .quality()
                    .is_some_and(|embedder| embedder.is_semantic());
            if before_pending == after_pending && before_semantic == after_semantic {
                // No AVAILABLE embedding registry entry exists in these
                // fixtures, so `registry_observed` is unreachable and the
                // production selector reduces to this three-way mapping.
                let expected = if before_semantic {
                    // bd-7hsgy: these fixtures have NO available embedding
                    // registry entry (stated two lines up), so a declared-
                    // semantic embedder is exactly the unconfirmed case. The
                    // posture path verifies a model directory without loading
                    // the weights, so it cannot assert the retrieval path is
                    // actually using them.
                    "neural_local_unconfirmed"
                } else if before_pending {
                    "ee_model2vec_download_pending"
                } else {
                    "frankensearch_hash_fallback"
                };
                return Ok((report, expected));
            }
        }
        Err("global embedder state kept transitioning across status builds".to_owned())
    }

    #[test]
    fn status_auto_declares_bundled_embedding_model_with_degradation() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        fresh_db_for_workspace(&workspace_path)?;

        let (report, expected_source) = stable_status_report_with_expected_source(&workspace_path)?;

        ensure(report.schema == MODEL_STATUS_SCHEMA_V2, "schema constant")?;
        ensure(report.registered_count == 1, "registered_count")?;
        ensure(report.available_count == 0, "available_count")?;
        ensure(
            report.reranker.registered_count == 0 && report.reranker.available_count == 0,
            "reranker counts empty",
        )?;
        ensure(
            report.active.source == expected_source,
            "active source must match the observed embedder state exactly",
        )?;
        ensure(
            report.active.source != "registry_observed",
            "an unavailable bundled declaration can never claim registry_observed",
        )?;
        ensure(report.degradations.len() == 1, "degradation count")?;
        ensure(
            report.degradations[0].code == "model_registry_no_available_entry",
            "degradation code",
        )?;
        let bundled_source = short_hashed_path(BUNDLED_EMBEDDING_DECLARATION_SOURCE_URI);
        ensure(
            report.model_lifecycle.models.iter().any(|entry| {
                entry.provider == ModelProvider::Model2Vec.as_str()
                    && entry.purpose == ModelPurpose::Embedding.as_str()
                    && entry.registry_status == "unavailable"
                    && entry.asset_provenance.source_uri.as_deref() == Some(bundled_source.as_str())
                    && entry.asset_provenance.model_revision.as_deref()
                        == Some(BUNDLED_EMBEDDING_MODEL_REVISION)
                    && entry.asset_provenance.registry_entry_id.as_deref()
                        == Some(entry.model_id.as_str())
            }),
            "bundled embedding row is declared unavailable until downloaded",
        )
    }

    #[test]
    fn lifecycle_surface_degradation_reports_lexical_only_readiness() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, _workspace_id) = fresh_db_for_workspace(&workspace_path)?;

        let report =
            build_model_lifecycle_report_for_workspace(&workspace_path, Some(&database_path), None)
                .map_err(|error| format!("lifecycle report: {error:?}"))?;
        let degradation = report
            .semantic_surface_degradation("search")
            .ok_or("missing search lifecycle degradation")?;

        ensure(
            degradation.code == "embed_model_unavailable",
            "lexical-only readiness should use the established embedder code",
        )?;
        ensure(
            degradation.message.contains("lexical-only"),
            "message should tell agents the quality mode is lexical-only",
        )
    }

    #[test]
    fn lifecycle_surface_degradation_reports_dimension_incompatible_readiness() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_registry_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000099",
            ModelProvider::Hash,
            "hash-384",
            ModelRegistryStatus::Available,
            384,
        )?;
        write_index_metadata(&workspace_path, 0)?;

        let report = lifecycle_report_with_fixture_selection(
            &workspace_path,
            &database_path,
            None,
            "mdl_01HQ3K5Z000000000000000099",
        )
        .map_err(|error| format!("lifecycle report: {error:?}"))?;
        let degradation = report
            .semantic_surface_degradation("search")
            .ok_or("missing search lifecycle degradation")?;

        ensure(
            degradation.code == "embed_model_unavailable",
            "dimension mismatch should reuse semantic-unavailable code",
        )?;
        ensure(
            degradation.severity == "high",
            "dimension mismatch severity",
        )?;
        ensure(
            degradation.message.contains("dimension-incompatible"),
            "message should distinguish dimension-incompatible quality",
        )?;
        ensure(
            degradation.repair.as_deref() == Some("ee index reembed --workspace ."),
            "dimension mismatch repair",
        )
    }

    /// GH#32: search and pack build the lifecycle report while holding a
    /// pinned read snapshot. The in-query probe must read the same index
    /// metadata a standalone `ee model status` reads, never a fabricated
    /// "does not record a vector dimension" reason from a probe that failed
    /// on a nested transaction.
    #[test]
    fn lifecycle_report_inside_pinned_read_snapshot_matches_standalone_probe() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_registry_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000032",
            ModelProvider::Hash,
            "hash-128",
            ModelRegistryStatus::Available,
            128,
        )?;
        write_index_metadata(&workspace_path, 0)?;

        let standalone = lifecycle_report_with_fixture_selection(
            &workspace_path,
            &database_path,
            None,
            "mdl_01HQ3K5Z000000000000000032",
        )
        .map_err(|error| format!("standalone lifecycle report: {error:?}"))?;

        let connection = DbConnection::open_file(&database_path)
            .map_err(|error| format!("open snapshot connection: {error}"))?;
        connection
            .begin_read_snapshot()
            .map_err(|error| format!("begin read snapshot: {error}"))?;
        let in_snapshot = lifecycle_report_with_fixture_selection(
            &workspace_path,
            &database_path,
            Some(&connection),
            "mdl_01HQ3K5Z000000000000000032",
        )
        .map_err(|error| format!("in-snapshot lifecycle report: {error:?}"))?;
        connection
            .commit_read_snapshot()
            .map_err(|error| format!("commit read snapshot: {error}"))?;

        let standalone_row = standalone.indexes.first().ok_or("standalone index row")?;
        let snapshot_row = in_snapshot.indexes.first().ok_or("in-snapshot index row")?;
        ensure(
            snapshot_row.stored_dimension == Some(128),
            format!(
                "in-snapshot probe must read storedDimension from meta.json: {:?}",
                snapshot_row.stored_dimension
            ),
        )?;
        ensure(
            snapshot_row.dimension_compatibility == standalone_row.dimension_compatibility,
            format!(
                "in-snapshot compatibility {:?} must match standalone {:?}",
                snapshot_row.dimension_compatibility, standalone_row.dimension_compatibility
            ),
        )?;
        ensure(
            snapshot_row.state == standalone_row.state,
            format!(
                "in-snapshot index state `{}` must match standalone `{}`",
                snapshot_row.state, standalone_row.state
            ),
        )?;
        ensure(
            in_snapshot.semantic_readiness.state == standalone.semantic_readiness.state,
            format!(
                "in-snapshot readiness `{}` must match standalone `{}`",
                in_snapshot.semantic_readiness.state, standalone.semantic_readiness.state
            ),
        )?;
        let surface = in_snapshot.semantic_surface_degradation("search");
        ensure(
            surface
                .as_ref()
                .is_none_or(|degradation| degradation.code != "embed_model_unavailable"),
            format!(
                "in-snapshot search surface must not stamp embed_model_unavailable: {surface:?}"
            ),
        )?;
        ensure(
            !in_snapshot.degraded.iter().any(|degradation| {
                degradation
                    .message
                    .contains("does not record a vector dimension")
            }),
            format!(
                "in-snapshot report must not fabricate a missing-dimension reason: {:?}",
                in_snapshot.degraded
            ),
        )
    }

    /// GH#32: when the index-status probe itself fails, the lifecycle report
    /// must say the readiness is unknown (not probed) and name the real
    /// cause, instead of claiming the semantic index is unavailable with a
    /// repair plan that cannot help.
    #[test]
    fn lifecycle_probe_failure_reports_unknown_not_unavailable() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_registry_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000033",
            ModelProvider::Hash,
            "hash-128",
            ModelRegistryStatus::Available,
            128,
        )?;
        // A regular file where the index directory belongs makes the status
        // probe fail at directory inspection, before any metadata is read.
        fs::write(workspace_path.join(".ee").join("index"), b"not a directory")
            .map_err(|error| format!("write index placeholder: {error}"))?;

        let report = lifecycle_report_with_fixture_selection(
            &workspace_path,
            &database_path,
            None,
            "mdl_01HQ3K5Z000000000000000033",
        )
        .map_err(|error| format!("lifecycle report: {error:?}"))?;

        ensure(
            report.semantic_readiness.state == "unknown",
            format!(
                "probe failure must leave readiness unknown: {}",
                report.semantic_readiness.state
            ),
        )?;
        let compatibility = &report.semantic_readiness.dimension_compatibility;
        ensure(
            compatibility.rule == "not_probed" && compatibility.compatible.is_none(),
            format!("probe failure must be reported as not probed: {compatibility:?}"),
        )?;
        ensure(
            compatibility
                .mismatch_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("could not be probed")),
            format!("probe failure reason must name the probe: {compatibility:?}"),
        )?;
        ensure(
            !report.degraded.iter().any(|degradation| {
                degradation
                    .message
                    .contains("does not record a vector dimension")
            }),
            format!(
                "probe failure must not fabricate a missing-dimension reason: {:?}",
                report.degraded
            ),
        )?;
        ensure(
            report
                .degraded
                .iter()
                .any(|degradation| degradation.code == "search_index_degraded"),
            "probe failure must surface the real index-status error",
        )?;

        let surface = report
            .semantic_surface_degradation("search")
            .ok_or("probe failure must still surface a lifecycle degradation")?;
        ensure(
            surface.code == "model_lifecycle_unknown",
            format!("surface code must be unknown, not unavailable: {surface:?}"),
        )?;
        ensure(
            surface.severity == "warning",
            format!("not-probed surface severity: {surface:?}"),
        )?;
        ensure(
            surface.message.contains("could not be probed")
                && surface.message.contains("not probed")
                && !surface.message.contains("lexical-only"),
            format!("surface message must describe the probe failure: {surface:?}"),
        )?;
        ensure(
            surface.repair.as_deref() == Some("ee model status --workspace . --json"),
            format!("not-probed repair must point at the standalone probe: {surface:?}"),
        )
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_snapshot_status_reuse_still_inspects_live_model_assets() -> TestResult {
        const MODEL_ID: &str = "mdl_01HQ3K5Z000000000000000061";
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        let writer = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        ensure_bundled_embedding_model_registered(&writer, &workspace_id)
            .map_err(|error| error.to_string())?;
        let asset_path = workspace_path.join("model-fixture.json");
        fs::write(&asset_path, b"before").map_err(|error| error.to_string())?;
        writer
            .insert_model_registry_entry(
                MODEL_ID,
                &CreateModelRegistryInput {
                    workspace_id: workspace_id.clone(),
                    provider: ModelProvider::Hash,
                    model_name: "hash-128".to_owned(),
                    purpose: ModelPurpose::Embedding,
                    dimension: Some(128),
                    distance_metric: Some(ModelDistanceMetric::Cosine),
                    status: ModelRegistryStatus::Available,
                    version: Some("v1".to_owned()),
                    source_uri: Some("model-fixture.json".to_owned()),
                    content_hash: Some(format!("blake3:{}", blake3::hash(b"before").to_hex())),
                    metadata_json: None,
                    last_checked_at: None,
                },
            )
            .map_err(|error| error.to_string())?;
        let generation = writer
            .get_workspace_generation(&workspace_id)
            .map_err(|error| error.to_string())?
            .ok_or("source generation")?;
        write_index_metadata(&workspace_path, generation)?;
        let index_dir = workspace_path.join(".ee").join("index");
        let lease = crate::core::run_cli_future(async {
            let cx = asupersync::Cx::current().ok_or("fixture runtime context missing")?;
            crate::core::index::IndexGenerationLease::read(&cx, &index_dir)
                .await
                .map_err(|error| error.to_string())
        })
        .map_err(|error| error.to_string())??;
        let connection =
            DbConnection::open_file_read_only(&database_path).map_err(|error| error.to_string())?;
        connection
            .begin_read_snapshot()
            .map_err(|error| error.to_string())?;
        let index_status = get_index_status_in_current_snapshot(
            &IndexStatusOptions {
                workspace_path: workspace_path.clone(),
                database_path: Some(database_path.clone()),
                index_dir: Some(index_dir),
            },
            &connection,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(index_status.health, IndexHealth::Ready);
        let probes_before = model_lifecycle_index_status_probes_for_test();

        // A same-length asset edit after index inspection must still be read
        // and rejected. The index lease does not freeze model files.
        fs::write(&asset_path, b"after!").map_err(|error| error.to_string())?;
        let report = build_model_lifecycle_report_for_workspace_with_selection(
            &workspace_path,
            Some(&database_path),
            Some(&connection),
            |_, _| Ok((Some(MODEL_ID.to_owned()), false)),
            Some(index_status),
        )
        .map_err(|error| format!("reused lifecycle report: {error:?}"))?;
        assert_eq!(
            model_lifecycle_index_status_probes_for_test(),
            probes_before
        );
        let model = report
            .models
            .iter()
            .find(|model| model.model_id == MODEL_ID)
            .ok_or("selected lifecycle model")?;
        assert_eq!(model.state, "corrupt");
        assert!(
            model
                .degraded
                .iter()
                .any(|degradation| degradation.code == "model_asset_corrupt")
        );
        connection
            .commit_read_snapshot()
            .map_err(|error| error.to_string())?;
        drop(lease);
        Ok(())
    }

    /// Synthetic assets exercise lifecycle inspection and rendering through an
    /// explicit selection. They cannot attest a production runtime identity.
    #[test]
    fn offline_fixture_lifecycle_matches_redacted_golden_without_mutating_evidence() -> TestResult {
        const MODEL_ID: &str = "mdl_01HQ3K5Z000000000000000060";
        const REVISION: &str = "hash-fixture-v1";
        const SOURCE_URI: &str = "models/hash-embedder-fixture.json";
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let asset_bytes = br#"{"schema":"ee.test_model_asset.v1","provider":"hash","dimension":384,"purpose":"model-lifecycle-readiness"}"#;
        let asset_path = workspace_path.join(SOURCE_URI);
        fs::create_dir_all(asset_path.parent().ok_or("model parent missing")?)
            .map_err(|error| error.to_string())?;
        fs::write(&asset_path, asset_bytes).map_err(|error| error.to_string())?;
        let content_hash = format!("blake3:{}", blake3::hash(asset_bytes).to_hex());
        let mut metadata = EmbeddingMetadataRecord::new(384, ModelDistanceMetric::Cosine);
        metadata.deterministic = true;
        metadata.model_revision = Some(REVISION.to_owned());
        connection
            .insert_model_registry_entry(
                MODEL_ID,
                &CreateModelRegistryInput {
                    workspace_id: workspace_id.clone(),
                    provider: ModelProvider::Hash,
                    model_name: "fnv1a-384-local".to_owned(),
                    purpose: ModelPurpose::Embedding,
                    dimension: Some(384),
                    distance_metric: Some(ModelDistanceMetric::Cosine),
                    status: ModelRegistryStatus::Available,
                    version: Some(REVISION.to_owned()),
                    source_uri: Some(SOURCE_URI.to_owned()),
                    content_hash: Some(content_hash.clone()),
                    metadata_json: Some(
                        metadata
                            .to_canonical_json()
                            .map_err(|error| error.to_string())?,
                    ),
                    last_checked_at: Some("2026-06-15T00:00:00Z".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        let source_generation = connection
            .get_workspace_generation(&workspace_id)
            .map_err(|error| error.to_string())?
            .ok_or("workspace generation missing")?;
        let index_dir = workspace_path.join(".ee").join("index");
        fs::create_dir_all(&index_dir).map_err(|error| error.to_string())?;
        let index_bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "schema": crate::core::index::INDEX_METADATA_SCHEMA_V2,
            "sourceGeneration": source_generation,
            "corpusRevision": crate::core::index::expected_index_corpus_revision().as_str(),
            "evidenceSecurityPolicyEpoch": crate::db::EVIDENCE_SECURITY_POLICY_EPOCH,
            "documentCount": 0,
            "documentCounts": {"memories": 0, "sessions": 0, "artifacts": 0, "rules": 0, "evidence": 0},
            "tierDocumentCounts": {"fast": 0, "quality": null, "lexical": cfg!(feature = "lexical-bm25").then_some(0)},
            "lastRebuildAt": "2026-06-15T00:00:01Z",
            "storedModelId": MODEL_ID,
            "storedModelRevision": REVISION,
            "storedModelHash": content_hash,
            "storedDimension": 384,
            "storedDistanceMetric": "cosine",
            "storedVectorDtype": "float32",
            "derivedFrom": [".ee/ee.db", SOURCE_URI],
        })).map_err(|error| error.to_string())?;
        fs::write(index_dir.join("meta.json"), &index_bytes).map_err(|error| error.to_string())?;
        write_empty_lifecycle_index_tiers(&index_dir, MODEL_ID, 384)?;
        let entries = connection
            .list_model_registry_entries(&workspace_id)
            .map_err(|error| error.to_string())?;
        let selected = entries
            .iter()
            .find(|entry| entry.id == MODEL_ID)
            .ok_or("fixture selection missing")?;

        let index_options = IndexStatusOptions {
            workspace_path: workspace_path.clone(),
            database_path: Some(database_path.clone()),
            index_dir: Some(index_dir.clone()),
        };
        let index_status = crate::core::index::get_index_status_with_embedder(
            &index_options,
            Some(&connection),
            false,
            &LifecycleFixtureEmbedder(MODEL_ID),
        );
        let report = build_model_lifecycle_report_with_index_status(
            &workspace_path,
            &database_path,
            &entries,
            Some(selected),
            false,
            index_status,
        );
        assert_eq!(report.semantic_readiness.state, "available");
        assert!(
            report.degraded.is_empty(),
            "ready fixture degradations: {:?}",
            report.degraded
        );
        let mut actual = report.data_json();
        actual["generatedAt"] = serde_json::json!("2026-06-15T00:00:01Z");
        actual["workspaceFingerprint"] = serde_json::json!("0123456789ab");
        let mut actual =
            serde_json::to_string_pretty(&actual).map_err(|error| error.to_string())?;
        actual.push('\n');
        assert!(
            !actual.contains(workspace_path.to_string_lossy().as_ref()),
            "absolute workspace path leaked"
        );
        let expected = include_str!(
            "../../tests/fixtures/golden/model_lifecycle/offline_local_readiness.json.golden"
        );
        assert_eq!(actual, expected, "offline lifecycle rendering golden");
        let mismatched_status = crate::core::index::get_index_status_with_embedder(
            &index_options,
            Some(&connection),
            false,
            &LifecycleFixtureEmbedder("different-lifecycle-fixture"),
        )
        .map_err(|error| error.to_string())?;
        assert_ne!(mismatched_status.health, IndexHealth::Ready);
        assert!(
            mismatched_status.last_check_error.as_deref().is_some_and(|error| error.contains("different embedding backends cannot be mixed")),
            "the same-dimension negative must exercise the production compatibility check: {:?}",
            mismatched_status.last_check_error,
        );
        assert_eq!(
            connection
                .list_model_registry_entries(&workspace_id)
                .map_err(|error| error.to_string())?,
            entries
        );
        assert_eq!(
            fs::read(&asset_path).map_err(|error| error.to_string())?,
            asset_bytes
        );
        assert_eq!(
            fs::read(index_dir.join("meta.json")).map_err(|error| error.to_string())?,
            index_bytes
        );
        Ok(())
    }

    #[test]
    fn status_uses_the_observed_registry_selection() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_embedding_metadata_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000001",
            ModelProvider::Hash,
            "fnv1a-256",
            ModelRegistryStatus::Available,
        )?;
        insert_registry_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000002",
            ModelProvider::Model2Vec,
            "minilm",
            ModelRegistryStatus::Disabled,
        )?;

        let report =
            status_report_with_fixture_selection(&workspace_path, "mdl_01HQ3K5Z000000000000000001")
                .map_err(|error| format!("status: {error:?}"))?;

        ensure(report.registered_count == 3, "registered_count")?;
        ensure(report.available_count == 1, "available_count")?;
        ensure(report.degradations.is_empty(), "no degradations")?;
        let selected = report
            .active
            .selected_registry_entry
            .as_ref()
            .ok_or("missing selected entry")?;
        ensure(selected.status == "available", "selected available")
    }

    #[test]
    fn status_and_lifecycle_share_selected_sibling_despite_available_external_model() -> TestResult
    {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_embedding_metadata_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000014",
            ModelProvider::External,
            "remote-api:previous-model",
            ModelRegistryStatus::Available,
        )?;
        let selected_id = "mdl_01HQ3K5Z000000000000000015";
        let model = RegisteredModel2Vec::potion_base_8m().map_err(|error| error.to_string())?;
        insert_embedding_metadata_entry_with_dimension(
            &database_path,
            &workspace_id,
            selected_id,
            ModelProvider::Model2Vec,
            model2vec_model_name(&model),
            ModelRegistryStatus::Available,
            model.dimension(),
        )?;
        write_index_metadata(&workspace_path, 0)?;

        // The artifact-admission tests establish runtime selection. This
        // explicit observation tests that both report surfaces carry the same
        // selected identity even when unrelated inventory sorts before it.
        let report = status_report_with_fixture_selection(&workspace_path, selected_id)
            .map_err(|error| format!("status: {error:?}"))?;
        assert_eq!(report.registered_count, 3);
        assert_eq!(report.available_count, 2);
        assert_eq!(
            report
                .active
                .selected_registry_entry
                .as_ref()
                .map(|entry| entry.id.as_str()),
            Some(selected_id),
        );
        assert_eq!(
            report
                .model_lifecycle
                .semantic_readiness
                .selected_model_id
                .as_deref(),
            Some(selected_id),
        );
        assert_eq!(
            report.model_lifecycle.indexes[0]
                .dimension_compatibility
                .expected_dimension,
            Some(model.dimension()),
        );
        assert_eq!(
            report.model_lifecycle.indexes[0]
                .dimension_compatibility
                .compatible,
            Some(false),
            "the stored 128d index must be compared with selected 256d 8M, not external inventory",
        );
        let connection = DbConnection::open_file(&database_path)
            .map_err(|error| format!("reopen db: {error}"))?;
        assert_eq!(
            connection
                .get_model_registry_entry("mdl_01HQ3K5Z000000000000000014")
                .map_err(|error| error.to_string())?
                .ok_or("external history missing")?
                .status,
            ModelRegistryStatus::Available,
            "reporting must preserve unrelated external availability",
        );
        Ok(())
    }

    #[test]
    fn status_reports_available_reranker_without_selecting_it_as_embedder() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_reranker_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000012",
            "ms-marco-minilm-l-6-v2",
            ModelRegistryStatus::Available,
        )?;

        let (report, expected_source) = stable_status_report_with_expected_source(&workspace_path)?;

        ensure(report.registered_count == 2, "registered_count")?;
        ensure(report.available_count == 1, "available_count")?;
        ensure(
            report.active.source == expected_source,
            "active source must match the observed embedder state exactly",
        )?;
        ensure(
            report.active.source != "registry_observed",
            "reranker must not become the active embedder source",
        )?;
        ensure(
            report.active.selected_registry_entry.is_none(),
            "active embedding selection should ignore reranker entries",
        )?;
        ensure(report.degradations.len() == 1, "degradation count")?;
        ensure(
            report.degradations[0].code == "model_registry_no_available_entry",
            "reranker-only registry should degrade semantic embedding status",
        )?;
        ensure(report.reranker.registered_count == 1, "reranker registered")?;
        ensure(report.reranker.available_count == 1, "reranker available")?;
        ensure(
            report.reranker.available_model_ids == vec!["ms-marco-minilm-l-6-v2"],
            "available reranker model ids",
        )?;
        let selected = report
            .reranker
            .selected_registry_entry
            .as_ref()
            .ok_or("selected reranker missing")?;
        ensure(selected.purpose == "reranker", "selected reranker purpose")?;

        let json = report.data_json();
        ensure(
            json["reranker"]["availableModelIds"] == serde_json::json!(["ms-marco-minilm-l-6-v2"]),
            "reranker JSON available ids",
        )
    }

    #[test]
    fn status_marks_oversized_available_embedding_model() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_embedding_metadata_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000006",
            ModelProvider::Hash,
            "oversized-4097",
            ModelRegistryStatus::Available,
            SemanticModelAdmissibilityBudget::local_default().max_dimension + 1,
        )?;

        let report = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("status: {error:?}"))?;

        ensure(report.registered_count == 2, "registered_count")?;
        ensure(report.available_count == 1, "available_count")?;
        ensure(
            report
                .degradations
                .iter()
                .any(|degradation| degradation.code == "semantic_dimension_exceeds_budget"),
            "semantic dimension degradation",
        )
    }

    #[test]
    fn status_does_not_reject_supported_512_dimension_model() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        let model = RegisteredModel2Vec::potion_base_32m().map_err(|error| error.to_string())?;
        assert_eq!(model.dimension(), 512);
        // This fixture tests the dimension budget only. Its synthetic source
        // does not claim that the real model artifacts have been admitted.
        insert_embedding_metadata_entry_with_dimension(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000007",
            ModelProvider::Model2Vec,
            model2vec_model_name(&model),
            ModelRegistryStatus::Available,
            model.dimension(),
        )?;

        let report = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("status: {error:?}"))?;
        assert_eq!(report.registered_count, 2);
        assert_eq!(report.available_count, 1);
        assert!(
            !report
                .degradations
                .iter()
                .any(|degradation| degradation.code == "semantic_dimension_exceeds_budget"),
            "the supported 32M model must fit the shared local dimension budget"
        );
        Ok(())
    }

    #[test]
    fn status_marks_no_available_entry_when_all_disabled() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_registry_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000003",
            ModelProvider::Hash,
            "fnv1a-256",
            ModelRegistryStatus::Disabled,
        )?;

        let report = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("status: {error:?}"))?;

        ensure(report.registered_count == 2, "registered_count")?;
        ensure(report.available_count == 0, "available_count")?;
        ensure(report.degradations.len() == 1, "degradation count")?;
        ensure(
            report.degradations[0].code == "model_registry_no_available_entry",
            "degradation code",
        )
    }

    #[test]
    fn status_json_aggregates_duplicate_model_degradations() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let report = ModelStatusReport {
            schema: MODEL_STATUS_SCHEMA_V2,
            workspace_path: workspace_path.clone(),
            database_path: workspace_path.join(".ee").join("ee.db"),
            active: ModelStatusActive::from_embedding_posture(
                fixture_embedding_posture(false, "unit_fixture", "hash:deterministic", 384),
                None,
            ),
            reranker: empty_reranker_status(),
            model_lifecycle: fixture_model_lifecycle_report(&workspace_path),
            staging_dirs: ModelStagingDirsReport::default(),
            registered_count: 2,
            available_count: 0,
            degradations: vec![
                ModelDegradation {
                    code: "model_registry_no_available_entry",
                    severity: "low",
                    message: "No available model entry.",
                    repair: Some("ee model list --workspace . --json"),
                    resolution: None,
                },
                ModelDegradation {
                    code: "model_registry_no_available_entry",
                    severity: "medium",
                    message: "Model registry has no available semantic model.",
                    repair: Some("ee doctor --json"),
                    resolution: None,
                },
            ],
        };

        let json = report.data_json();
        let degraded = json["degradations"]
            .as_array()
            .ok_or_else(|| "model status degradations should be an array".to_string())?;

        ensure(
            degraded.len() == 1,
            format!("duplicate model degradations should collapse: {degraded:?}"),
        )?;
        ensure(
            degraded[0]["code"] == "model_registry_no_available_entry",
            "aggregate should preserve the model degraded code",
        )?;
        ensure(
            degraded[0]["severity"] == "medium",
            "aggregate should escalate to the worst severity",
        )?;
        ensure(
            degraded[0]["repair"] == "ee doctor --json",
            "aggregate should keep the highest-severity repair hint",
        )?;
        ensure(
            degraded[0]["sources"] == serde_json::json!(["model_status"]),
            "aggregate should expose the model status source label",
        )
    }

    #[test]
    fn reranker_model_degradations_do_not_publish_placeholder_repairs() -> TestResult {
        let degraded = model_degradations_data_json(
            "model_status",
            &[DEG_RERANK_MODEL_MISSING, DEG_RERANK_MODEL_CORRUPT],
        );
        ensure(degraded.len() == 2, "reranker degradation count")?;
        for entry in degraded {
            ensure(
                entry["repair"].is_null(),
                format!("reranker repair must be null: {entry}"),
            )?;
            ensure(
                entry["resolution"] == AUTOMATIC_REPAIR_UNAVAILABLE,
                format!("reranker resolution must be explicit: {entry}"),
            )?;
            ensure(
                !entry.to_string().contains("/path/to/"),
                format!("reranker degradation contains placeholder path: {entry}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn reranker_fetch_without_operator_artifact_has_no_fake_repair() -> TestResult {
        let error = fetch_rerank_model(&ModelFetchOptions {
            workspace_path: Path::new("."),
            database_path: None,
            model_id: DEFAULT_RERANK_MODEL_ALIAS,
            from_file: None,
            model_store_root: None,
        })
        .expect_err("reranker fetch without --from-file must fail");

        ensure(
            error.repair().is_none(),
            "reranker fetch without an operator artifact must not invent a repair",
        )?;
        ensure(
            error.message().contains(AUTOMATIC_REPAIR_UNAVAILABLE),
            "reranker fetch error must expose automatic_repair_unavailable",
        )
    }

    #[test]
    fn embedding_fetch_requests_resolve_exact_pinned_models_and_aliases() -> TestResult {
        for (request, expected_name, expected_dimension, expected_revision) in [
            (
                "embedding-default",
                BUNDLED_EMBEDDING_MODEL_ID,
                256,
                BUNDLED_EMBEDDING_MODEL_REVISION,
            ),
            (
                " POTION-MULTILINGUAL-128m ",
                BUNDLED_EMBEDDING_MODEL_ID,
                256,
                BUNDLED_EMBEDDING_MODEL_REVISION,
            ),
            (
                "minishlab/potion-multilingual-128M",
                BUNDLED_EMBEDDING_MODEL_ID,
                256,
                BUNDLED_EMBEDDING_MODEL_REVISION,
            ),
            (
                "potion-base-8M",
                "potion-base-8m",
                256,
                "bf8b056651a2c21b8d2565580b8569da283cab23",
            ),
            (
                "MINISHLAB/POTION-BASE-8m",
                "potion-base-8m",
                256,
                "bf8b056651a2c21b8d2565580b8569da283cab23",
            ),
            (
                "potion-base-32M",
                "potion-base-32m",
                512,
                "1e5a03f8eeb2c98b928fbbd846f22f816360919f",
            ),
            (
                " minishlab/potion-base-32M ",
                "potion-base-32m",
                512,
                "1e5a03f8eeb2c98b928fbbd846f22f816360919f",
            ),
        ] {
            let model = resolve_embedding_model_request(request)
                .map_err(|error| error.message().to_owned())?
                .ok_or_else(|| format!("built-in request {request:?} was not resolved"))?;
            assert_eq!(model2vec_model_name(&model), expected_name, "{request}");
            assert_eq!(model.dimension(), expected_dimension, "{request}");
            assert_eq!(
                model.download_manifest().revision,
                expected_revision,
                "{request}"
            );
            assert_eq!(
                model.download_manifest().dimension,
                Some(expected_dimension),
                "{request}"
            );
        }

        let default = resolve_embedding_model_request(DEFAULT_EMBEDDING_MODEL_ALIAS)
            .map_err(|error| error.message().to_owned())?
            .ok_or_else(|| "default registration missing".to_owned())?;
        let smaller = resolve_embedding_model_request("potion-base-8M")
            .map_err(|error| error.message().to_owned())?
            .ok_or_else(|| "8M registration missing".to_owned())?;
        assert_eq!(default.download_manifest(), &ModelManifest::potion_128m());
        assert_eq!(default.dimension(), smaller.dimension());
        assert_ne!(
            model_manifest_sha256_fingerprint(default.download_manifest()),
            model_manifest_sha256_fingerprint(smaller.download_manifest()),
            "equal dimensions must not collapse different pinned models"
        );
        Ok(())
    }

    #[test]
    fn embedding_fetch_requests_do_not_alias_unknown_repositories_or_models() -> TestResult {
        for request in [
            "",
            "potion",
            "potion-base-2M",
            "potion-base-8M-extra",
            "other/potion-base-8M",
            "minishlab/other/potion-base-8M",
            "minishlab/potion-base-8M@main",
            "https://huggingface.co/minishlab/potion-base-8M",
            "rerank-default",
        ] {
            assert!(
                resolve_embedding_model_request(request)
                    .map_err(|error| error.message().to_owned())?
                    .is_none(),
                "{request:?} must not select a default or differently sourced model"
            );
        }
        Ok(())
    }

    #[test]
    fn unknown_model_fetch_repair_does_not_name_the_reranker() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let model_store = temp.path().join("models");
        for request in [
            "blink-multilingual-64M",
            "minishlab/blink-multilingual-64M",
            "potion-base-2M",
        ] {
            let options = ModelFetchOptions {
                workspace_path: temp.path(),
                database_path: None,
                model_id: request,
                from_file: None,
                model_store_root: Some(&model_store),
            };
            for result in [fetch_model(&options), fetch_rerank_model(&options)] {
                let error = result.expect_err("an unpinned model id is refused");
                assert!(matches!(error, DomainError::Usage { .. }));
                assert!(error.message().contains("unknown model"), "{request}");
                assert_eq!(
                    error.repair(),
                    Some("ee model fetch --help"),
                    "the repair for {request:?} must not name the reranker"
                );
            }
        }
        assert!(!temp.path().join(".ee").exists());
        assert!(!model_store.exists());
        Ok(())
    }

    #[test]
    fn embedding_fetch_routes_all_registered_models_before_any_storage_write() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let source = temp.path().join("unverified-model.bin");
        let model_store = temp.path().join("models");
        for (request, expected_fetch_name) in [
            ("embedding-default", "embedding-default"),
            ("potion-multilingual-128M", "embedding-default"),
            ("potion-base-8M", "potion-base-8m"),
            ("minishlab/potion-base-8M", "potion-base-8m"),
            ("potion-base-32M", "potion-base-32m"),
            ("minishlab/potion-base-32M", "potion-base-32m"),
        ] {
            let options = ModelFetchOptions {
                workspace_path: temp.path(),
                database_path: None,
                model_id: request,
                from_file: Some(&source),
                model_store_root: Some(&model_store),
            };
            for result in [fetch_model(&options), fetch_rerank_model(&options)] {
                let error = result.expect_err("embedding models require their pinned manifest");
                assert!(matches!(error, DomainError::Usage { .. }));
                assert!(error.message().contains("pinned frankensearch manifest"));
                assert!(error.message().contains("--from-file"));
                assert!(!error.message().contains("unknown model"));
                let expected_repair = format!("ee model fetch {expected_fetch_name}");
                assert_eq!(
                    error.repair(),
                    Some(expected_repair.as_str()),
                    "repair must retain the selected model: {request}"
                );
            }
        }
        assert!(!temp.path().join(".ee").exists());
        assert!(!model_store.exists());
        assert!(!source.exists());
        Ok(())
    }

    #[test]
    fn embedding_fetch_never_nests_a_sibling_inside_direct_model_artifacts() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let direct_model = temp.path().join(POTION_MODEL_NAME);
        fs::create_dir(&direct_model).map_err(|error| error.to_string())?;
        let artifact = direct_model.join("model.safetensors");
        let original_bytes = b"existing model artifacts, including incomplete offline copies";
        fs::write(&artifact, original_bytes).map_err(|error| error.to_string())?;

        for name in ["potion-base-8m", "potion-base-32m"] {
            let model = RegisteredModel2Vec::builtin(name)
                .ok_or("missing built-in registration")?
                .map_err(|error| error.to_string())?;
            let error = embedding_model_fetch_destination(&direct_model, &model)
                .expect_err("a direct model directory cannot contain a sibling download");
            assert!(error.message().contains("parent model-store directory"));
            assert!(error.message().contains(name));
            assert_eq!(
                error.repair(),
                Some(format!("EE_EMBED_MODEL_DIR= ee model fetch {name} --workspace .").as_str()),
            );
            assert!(!direct_model.join(name).exists());
            assert_eq!(
                fs::read(&artifact).map_err(|error| error.to_string())?,
                original_bytes
            );
            assert_eq!(
                embedding_model_fetch_destination(temp.path(), &model)
                    .map_err(|error| error.message().to_owned())?,
                temp.path().join(name),
                "a parent model store remains a valid sibling destination",
            );
        }
        let default = RegisteredModel2Vec::potion_128m().map_err(|error| error.to_string())?;
        assert_eq!(
            embedding_model_fetch_destination(&direct_model, &default)
                .map_err(|error| error.message().to_owned())?,
            direct_model,
            "the matching canonical directory remains repairable",
        );
        Ok(())
    }

    #[test]
    fn embedding_fetch_store_resolution_only_allows_an_absent_implicit_database() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        assert!(matches!(
            model_fetch_database_path(&workspace_path, None),
            Ok(None)
        ));
        assert!(!workspace_path.join(".ee").exists());
        let explicit = workspace_path.join("missing.db");
        assert!(matches!(
            model_fetch_database_path(&workspace_path, Some(&explicit)),
            Err(DomainError::WorkspaceStoreMissing { .. })
        ));
        fs::create_dir_all(workspace_path.join(".ee/ee.db")).map_err(|error| error.to_string())?;
        assert!(matches!(
            model_fetch_database_path(&workspace_path, None),
            Err(DomainError::Storage { .. })
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn embedding_fetch_rejects_a_dangling_database_symlink() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        fs::create_dir_all(workspace_path.join(".ee")).map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(
            workspace_path.join("missing.db"),
            workspace_path.join(".ee/ee.db"),
        )
        .map_err(|error| error.to_string())?;
        let error = model_fetch_database_path(&workspace_path, None)
            .expect_err("a dangling database link must not opt out of registration");
        assert!(error.message().contains("symlink component"));
        Ok(())
    }

    #[test]
    fn machine_model_fetch_report_does_not_claim_workspace_registration() {
        let report = ModelFetchReport {
            schema: MODEL_FETCH_SCHEMA_V2,
            workspace_path: PathBuf::from("/workspace"),
            database_path: None,
            model_id: POTION_MODEL_NAME.to_string(),
            model_purpose: "embedding",
            source_path: PathBuf::from("https://huggingface.co/model"),
            stored_path: PathBuf::from("/cache/model"),
            copied: false,
            content_length_bytes: 1,
            hash_blake3: "a".repeat(64),
            hash_sha256: "b".repeat(64),
            registry_entry: None,
        };
        let value = report.data_json();
        assert_eq!(value["schema"], MODEL_FETCH_SCHEMA_V2);
        assert_eq!(value.get("databasePath"), Some(&serde_json::Value::Null));
        assert_eq!(value.get("registryEntry"), Some(&serde_json::Value::Null));
        assert!(!report.human_summary().contains("Registered model:"));
        assert!(report.human_summary().contains("machine cache"));
    }

    #[test]
    fn model_source_redaction_preserves_placeholder_boundaries() -> TestResult {
        let path = "/tmp/model/api_key=private-model-token";
        ensure(
            crate::policy::redact_secret_like_content(path).redacted,
            "fixture must exercise secret redaction inside a path",
        )?;
        ensure(
            redact_model_source_uri(path) == "[REDACTED_PATH]",
            "nested path secret must produce one complete path placeholder",
        )?;
        let source = "file:///tmp/model/weights.json?api_key=private-query-token";
        let redacted = redact_model_source_uri(source);
        ensure(
            redacted.starts_with("file://[REDACTED_PATH]?api_key="),
            format!("path redaction must preserve the query boundary: {redacted}"),
        )?;
        ensure(
            !redacted.contains("private-query-token") && redacted.contains("[REDACTED:"),
            format!("query secrets must still be redacted: {redacted}"),
        )?;
        ensure(
            redact_model_source_uri(&redacted) == redacted,
            "model source redaction must be idempotent",
        )
    }

    #[test]
    fn model_registry_entry_json_redacts_sensitive_source_uri() -> TestResult {
        let entry = model_entry_with_source(
            "file:///Users/alice/private/models/model.json?api_key=redaction-fixture",
        );

        let json = entry.data_json().to_string();

        ensure(
            json.contains("[REDACTED_PATH]"),
            format!("model entry JSON should redact absolute path: {json}"),
        )?;
        ensure(
            json.contains("[REDACTED:"),
            format!("model entry JSON should redact secret-like source URI: {json}"),
        )?;
        ensure(
            !json.contains("/Users/alice") && !json.contains("redaction-fixture"),
            format!("model entry JSON leaked sensitive source URI: {json}"),
        )
    }

    #[test]
    fn model_status_and_list_redact_selected_entry_source_uri() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let entry = model_entry_with_source(
            "file:///Volumes/USBNVME16TB/private/models/model.json#token=redaction-fixture",
        );
        let report = ModelStatusReport {
            schema: MODEL_STATUS_SCHEMA_V2,
            workspace_path: workspace_path.clone(),
            database_path: workspace_path.join(".ee").join("ee.db"),
            active: ModelStatusActive::from_embedding_posture(
                fixture_embedding_posture(true, "registry_observed", "registry:private-model", 384),
                Some(entry.clone()),
            ),
            reranker: empty_reranker_status(),
            model_lifecycle: fixture_model_lifecycle_report(&workspace_path),
            staging_dirs: ModelStagingDirsReport::default(),
            registered_count: 1,
            available_count: 1,
            degradations: Vec::new(),
        };
        let list = ModelListReport {
            schema: MODEL_LIST_SCHEMA_V1,
            workspace_path: workspace_path.clone(),
            database_path: workspace_path.join(".ee").join("ee.db"),
            workspace_id: "wsp_output_redaction".to_owned(),
            entries: vec![entry],
            degradations: Vec::new(),
        };

        for (surface, value) in [("status", report.data_json()), ("list", list.data_json())] {
            let json = value.to_string();
            ensure(
                json.contains("[REDACTED_PATH]"),
                format!("model {surface} JSON should redact absolute path: {json}"),
            )?;
            ensure(
                !json.contains("/Volumes/USBNVME16TB") && !json.contains("redaction-fixture"),
                format!("model {surface} JSON leaked sensitive source URI: {json}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn model_reembed_and_index_status_share_byte_identical_embedding_posture() -> TestResult {
        let posture =
            fixture_embedding_posture(true, "registry_observed", "potion-multilingual-128M", 256)
                .with_vector_coverage(EmbeddingVectorCoverage::new(7, 11));
        let active = ModelStatusActive::from_embedding_posture(posture.clone(), None);
        let reembed = ReembedEmbeddingSummary::from_posture(posture.clone());
        let index_status = IndexStatusReport {
            health: IndexHealth::Ready,
            index_dir: PathBuf::from("/tmp/ee-index"),
            database_path: PathBuf::from("/tmp/ee.db"),
            embedding: Some(posture.clone()),
            index_exists: true,
            index_file_count: 4,
            index_size_bytes: 128,
            db_memory_count: 7,
            db_session_count: 0,
            db_artifact_count: 0,
            db_rule_count: 0,
            db_evidence_count: 0,
            db_evidence_admitted_count: 0,
            db_evidence_quarantined_count: 0,
            db_evidence_denied_count: 0,
            db_generation: Some(11),
            index_generation: Some(11),
            expected_corpus_revision: "blake3:test".to_owned(),
            actual_corpus_revision: Some("blake3:test".to_owned()),
            index_document_count: Some(7),
            index_document_counts: None,
            last_rebuild_at: Some("2026-06-18T00:00:00Z".to_owned()),
            last_check_error: None,
            repair_hint: None,
            elapsed_ms: 1.0,
        };
        let expected = posture.data_json();

        ensure(
            active.data_json()["posture"] == expected,
            "model status active should emit the shared posture serializer",
        )?;
        ensure(
            reembed.data_json()["posture"] == expected,
            "index reembed should emit the shared posture serializer",
        )?;
        ensure(
            index_status.data_json()["embedding"] == expected,
            "index status should emit the shared posture serializer",
        )?;
        ensure(
            active.data_json()["posture"]["schema"] == EMBEDDING_POSTURE_SCHEMA_V1,
            "shared posture schema should be pinned",
        )?;
        ensure(
            active.data_json()["posture"]["vector_coverage"]
                == serde_json::json!({"embedded": 7, "total": 11}),
            "shared posture should carry vector coverage",
        )
    }

    #[test]
    fn list_returns_entries_in_registry_order() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_registry_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000004",
            ModelProvider::Model2Vec,
            "minilm",
            ModelRegistryStatus::Available,
        )?;
        insert_registry_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000005",
            ModelProvider::Hash,
            "fnv1a-256",
            ModelRegistryStatus::Available,
        )?;

        let report = build_model_list_report(&ModelListOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("list: {error:?}"))?;

        ensure(report.schema == MODEL_LIST_SCHEMA_V1, "schema constant")?;
        ensure(report.entries.len() == 3, "entries length")?;
        // list_model_registry_entries orders by purpose, provider, model_name, id
        ensure(report.entries[0].provider == "hash", "first hash")?;
        ensure(
            report.entries[1].provider == "model2vec",
            "second model2vec",
        )?;
        ensure(
            report.entries[2].model_name == BUNDLED_EMBEDDING_MODEL_ID,
            "bundled model auto-declared",
        )?;
        ensure(report.degradations.is_empty(), "no degradations")
    }

    #[test]
    fn list_reports_reranker_only_registry_as_no_available_embedding() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        let (database_path, workspace_id) = fresh_db_for_workspace(&workspace_path)?;
        insert_reranker_entry(
            &database_path,
            &workspace_id,
            "mdl_01HQ3K5Z000000000000000013",
            "ms-marco-minilm-l-6-v2",
            ModelRegistryStatus::Available,
        )?;

        let report = build_model_list_report(&ModelListOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("list: {error:?}"))?;

        ensure(
            report.entries.len() == 2,
            "reranker plus bundled embedding listed",
        )?;
        ensure(report.degradations.len() == 1, "degradation count")?;
        ensure(
            report.degradations[0].code == "model_registry_no_available_entry",
            "reranker-only list should degrade semantic embedding status",
        )
    }

    #[test]
    fn json_renderings_are_stable_and_versioned() -> TestResult {
        let (_temp, workspace_path) = make_workspace()?;
        fresh_db_for_workspace(&workspace_path)?;

        let status = build_model_status_report(&ModelStatusOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("status: {error:?}"))?;
        let status_json = status.data_json();
        ensure(
            status_json["schema"] == MODEL_STATUS_SCHEMA_V2,
            "status schema",
        )?;
        ensure(
            status_json["active"]["fastModelId"].is_string(),
            "fastModelId is string",
        )?;
        // Status auto-declares the bundled embedding model on a fresh
        // database (see status_auto_declares_bundled_embedding_model_with_
        // degradation), so a fresh workspace reports exactly one registered
        // entry — the pre-auto-declaration expectation of zero was stale.
        ensure(status_json["registeredCount"] == 1, "registeredCount json")?;

        let list = build_model_list_report(&ModelListOptions {
            workspace_path: &workspace_path,
            database_path: None,
        })
        .map_err(|error| format!("list: {error:?}"))?;
        let list_json = list.data_json();
        ensure(list_json["schema"] == MODEL_LIST_SCHEMA_V1, "list schema")?;
        ensure(list_json["entries"].is_array(), "entries is array")
    }

    // ── GH#30: Model2Vec directory assets in the lifecycle observer ───────

    fn lifecycle_entry(
        provider: ModelProvider,
        purpose: ModelPurpose,
        source_uri: &Path,
    ) -> StoredModelRegistryEntry {
        StoredModelRegistryEntry {
            id: "mdl_01HQ3K5Z0000000000000000GH30".to_owned(),
            workspace_id: "wsp_gh30".to_owned(),
            provider,
            model_name: BUNDLED_EMBEDDING_MODEL_ID.to_owned(),
            purpose,
            dimension: Some(256),
            distance_metric: Some(ModelDistanceMetric::Cosine),
            status: ModelRegistryStatus::Available,
            version: None,
            source_uri: Some(source_uri.to_string_lossy().into_owned()),
            content_hash: None,
            metadata_json: None,
            created_at: "2026-08-27T00:00:00Z".to_owned(),
            updated_at: "2026-08-27T00:00:00Z".to_owned(),
            last_checked_at: None,
        }
    }

    #[test]
    fn model2vec_directory_asset_is_judged_by_manifest_verification_not_file_shape() -> TestResult {
        let tmp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let model_dir = tmp.path().join(POTION_MODEL_NAME);
        fs::create_dir_all(&model_dir).map_err(|error| error.to_string())?;
        // A directory that is missing the pinned artifacts must fail the same
        // manifest verification the runtime applies — and say so, rather than
        // being rejected for merely not being a regular file.
        let entry = lifecycle_entry(
            ModelProvider::Model2Vec,
            ModelPurpose::Embedding,
            &model_dir,
        );
        let inspection = inspect_model_lifecycle_asset(&entry, tmp.path());
        ensure(
            inspection.state == "corrupt",
            "unverified directory is corrupt",
        )?;
        ensure(
            inspection
                .degraded
                .iter()
                .any(|degradation| degradation.message.contains("pinned manifest verification")),
            format!(
                "expected a manifest-verification degradation, got {:?}",
                inspection.degraded
            ),
        )?;
        ensure(
            !inspection
                .degraded
                .iter()
                .any(|degradation| degradation.message.contains("not a regular file")),
            "a Model2Vec directory must not be rejected for its shape",
        )?;
        ensure(
            inspection.degraded.iter().all(|degradation| {
                degradation.repair.as_deref()
                    == Some("ee model fetch embedding-default --workspace .")
            }),
            "repair must point at re-fetching the bundled model",
        )
    }

    #[test]
    fn model2vec_lifecycle_repairs_keep_the_selected_model_identity() -> TestResult {
        let tmp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let model_dir = tmp.path().join("selected-model");
        fs::create_dir_all(&model_dir).map_err(|error| error.to_string())?;
        for (model_name, expected_repair) in [
            (
                "potion-base-8m",
                Some("ee model fetch potion-base-8m --workspace ."),
            ),
            (
                "potion-base-32m",
                Some("ee model fetch potion-base-32m --workspace ."),
            ),
            ("unregistered-model", None),
        ] {
            let mut entry = lifecycle_entry(
                ModelProvider::Model2Vec,
                ModelPurpose::Embedding,
                &model_dir,
            );
            entry.model_name = model_name.to_owned();
            let inspection = inspect_model_lifecycle_asset(&entry, tmp.path());
            assert_eq!(inspection.state, "corrupt", "{model_name}");
            assert!(!inspection.provenance_complete, "{model_name}");
            assert!(inspection.asset_hash.is_none(), "{model_name}");
            let failure = inspection
                .degraded
                .iter()
                .find(|entry| entry.message.contains("pinned manifest verification"))
                .ok_or_else(|| format!("missing manifest rejection for {model_name}"))?;
            assert_eq!(failure.code, "model_asset_corrupt");
            assert_eq!(failure.repair.as_deref(), expected_repair, "{model_name}");
        }
        Ok(())
    }

    #[test]
    fn non_model2vec_directory_asset_is_still_rejected_as_not_a_regular_file() -> TestResult {
        let tmp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let asset_dir = tmp.path().join("rerank-model");
        fs::create_dir_all(&asset_dir).map_err(|error| error.to_string())?;
        for (provider, purpose) in [
            (ModelProvider::External, ModelPurpose::Reranker),
            (ModelProvider::Model2Vec, ModelPurpose::Reranker),
            (ModelProvider::FastEmbed, ModelPurpose::Embedding),
        ] {
            let entry = lifecycle_entry(provider, purpose, &asset_dir);
            let inspection = inspect_model_lifecycle_asset(&entry, tmp.path());
            ensure(inspection.state == "corrupt", "directory asset is corrupt")?;
            ensure(
                inspection
                    .degraded
                    .iter()
                    .any(|degradation| degradation.message.contains("not a regular file")),
                format!("{provider:?}/{purpose:?} must keep the regular-file rule"),
            )?;
        }
        Ok(())
    }

    /// The positive half of GH#30 needs the real pinned artifacts, so it runs
    /// only where the bundled model has already been fetched; elsewhere it
    /// records why it did not run instead of failing.
    #[test]
    fn model2vec_verified_directory_reports_available() -> TestResult {
        let model_dir = potion_model_destination_dir(&default_embedder_model_root());
        if !crate::core::index::verified_potion_model_dir(&model_dir) {
            eprintln!(
                "skipping: no verified Model2Vec directory at {}",
                model_dir.display()
            );
            return Ok(());
        }
        let mut entry = lifecycle_entry(
            ModelProvider::Model2Vec,
            ModelPurpose::Embedding,
            &model_dir,
        );
        entry.content_hash = Some(format!("blake3:{}", "0".repeat(64)));
        let inspection = inspect_model_lifecycle_asset(&entry, model_dir.as_path());
        ensure(
            inspection.state == "available",
            format!(
                "verified directory must be available, got {:?}",
                inspection.degraded
            ),
        )?;
        ensure(
            inspection.degraded.is_empty(),
            "no degradations for a verified directory",
        )?;
        ensure(
            inspection.asset_hash.is_none(),
            "no single-file digest for a directory",
        )?;
        ensure(
            inspection.provenance_complete,
            "content_hash present => provenance complete",
        )
    }

    #[test]
    fn same_embedder_identity_tolerates_provider_prefix_and_case() -> TestResult {
        ensure(
            same_embedder_identity("potion-multilingual-128M", "potion-multilingual-128M"),
            "exact match",
        )?;
        ensure(
            same_embedder_identity(
                "model2vec/potion-multilingual-128M",
                "potion-multilingual-128M",
            ),
            "provider-prefixed spelling",
        )?;
        ensure(
            same_embedder_identity(
                "potion-multilingual-128M",
                "minishlab/potion-multilingual-128m",
            ),
            "repo-prefixed spelling with case difference",
        )?;
        ensure(
            !same_embedder_identity("potion-multilingual-128M", "hash"),
            "hash fallback never matches a semantic model",
        )?;
        ensure(
            !same_embedder_identity("potion-multilingual-128M", "potion-multilingual-256M"),
            "different model sizes differ",
        )?;
        ensure(!same_embedder_identity("", ""), "empty ids never match")?;
        ensure(
            !same_embedder_identity("model2vec/", "model2vec/"),
            "prefix-only ids never match",
        )
    }
}

#[cfg(test)]
mod remote_backend_status_tests {
    use super::*;
    use crate::core::index::EmbeddingPosture;
    use crate::models::{
        EMBEDDING_POSTURE_MODE_DETERMINISTIC_HASH, EMBEDDING_POSTURE_MODE_NEURAL_LOCAL,
        EMBEDDING_POSTURE_SCHEMA_V1,
    };

    fn posture(mode: &'static str, semantic: bool) -> EmbeddingPosture {
        EmbeddingPosture {
            schema: EMBEDDING_POSTURE_SCHEMA_V1,
            mode,
            semantic,
            source: "test".to_owned(),
            fast_model_id: "test-embedder".to_owned(),
            fast_dimension: 384,
            quality_model_id: None,
            quality_dimension: None,
            deterministic: true,
            registered_model_count: 0,
            available_model_count: 0,
            selected_registry_model: None,
            vector_coverage: crate::core::index::EmbeddingVectorCoverage::default(),
        }
    }

    #[test]
    fn a_remote_posture_reports_the_remote_backend() {
        // The remote embedder is semantic too, so the mode must win over the
        // semantic flag or this would report neural_local.
        assert_eq!(
            backend_for_posture(&posture(EMBEDDING_POSTURE_MODE_NEURAL_REMOTE, true)),
            EmbedBackend::RemoteApi
        );
    }

    #[test]
    fn a_local_semantic_posture_still_reports_neural_local() {
        assert_eq!(
            backend_for_posture(&posture(EMBEDDING_POSTURE_MODE_NEURAL_LOCAL, true)),
            EmbedBackend::NeuralLocal
        );
    }

    #[test]
    fn a_non_semantic_posture_reports_the_hash_fallback() {
        assert_eq!(
            backend_for_posture(&posture(EMBEDDING_POSTURE_MODE_DETERMINISTIC_HASH, false)),
            EmbedBackend::HashFallback
        );
    }
}
