pub mod block_stream;
pub mod chat_segments;
pub mod errors;
pub mod json_normalizer;
pub mod loop_controller;
pub mod models;
pub mod narrative_blocks;
pub mod openai_compatible;
pub mod prompts;
pub mod protocol;
pub mod provider;
pub mod streaming;
pub mod strict_json;

pub use block_stream::{
    BlockPreview, BlockStreamError, BlockStreamGate, epistemic_label_vi, kind_label_vi,
    omniscient_perspective, player_perspective, scope_visibility, visibility_label_vi,
};
pub use errors::AiAdapterError;
pub use json_normalizer::{NormalizerError, normalize_narrow_json};
pub use loop_controller::{LoopController, LoopDirective, LoopError, LoopMode, PreflightBudget};
pub use models::{
    DISCOVERY_NEVER_AUTO_SELECTS_FIRST, DebounceGate, DiscoveredModel, ModelCacheKey,
    ModelDiscoveryCache, ModelDiscoveryOutcome, ModelDiscoveryService, ModelDiscoverySource,
    ModelDiscoveryState, fetch_models, filter_models, models_endpoint, resolve_selection,
    should_trigger_fetch,
};
pub use openai_compatible::OpenAiCompatibleAdapter;
pub use prompts::build_system_prompt_m1;
pub use protocol::{
    AgentWireMessage, FinalResultProposal, NeedFileRequest, ProposedEdgeDraft,
    ProposedLocationDraft, ProposedNpcDraft, ProposedPlayerDraft, ProposedStateUpdate,
    WorldDraftProposal,
};
pub use provider::{
    AgentRequest, AiProvider, BoxFuture, ChatMessage, ChatRole, ModelInfo, ProbeReport,
    ProviderCapabilities, ProviderProfileConfig, RawModelResponse, ResponseFormatPreference,
    StreamProgress, normalize_base_url,
};
pub use streaming::{
    AssembledStream, CompletedToolCall, FinishReason, StreamAssembler, StreamDecision, StreamEnd,
    StreamError, StreamEvent, StreamLimits, StreamMode, StreamPart,
};
pub use strict_json::{StrictJsonError, parse_strict_json};
