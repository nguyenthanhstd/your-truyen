pub mod archive;
pub mod connection;
pub mod context_files;
pub mod fts_search;
pub mod management_commit;
pub mod markdown_export;
pub mod migrations;
pub mod rag_guides;
pub mod recovery;
pub mod save_clone;
pub mod snapshot_reader;
pub mod snapshots;
pub mod starter_kit;
pub mod trace_retention;
pub mod turn_commit;
pub mod turn_rewind;
pub mod user_notes_store;

pub use connection::{ConnectionError, open_in_memory_connection, open_save_connection};
pub use context_files::{ContextFileError, ContextFileStore, FileContentResult};
pub use fts_search::{
    DEFAULT_SEARCH_PAGE_SIZE, MAX_SEARCH_PAGE_SIZE, SearchHitSource, TranscriptSearchError,
    TranscriptSearchHit, TranscriptSearchPage, register_search_functions, search_transcript,
    unicode_lower,
};
pub use management_commit::{
    ManagementChange, ManagementCommitError, ManagementCommitOutcome, commit_management_change,
    read_character_profile,
};
pub use markdown_export::{
    EXPORT_FORMAT_VERSION, EXPORT_MANIFEST_FILE, EXPORT_WORLD_DIR, ExportFile, ExportManifest,
    LoreImportFile, LoreImportOutcome, LoreImportPreview, MarkdownExportError, commit_lore_import,
    export_world_markdown, preview_lore_import, read_export_manifest, safe_relative_path,
    verify_export,
};
pub use migrations::{Migration, MigrationError, run_migrations};
pub use recovery::{
    AttemptStatus, ExchangeRecord, JournalEntry, NormalizationStep, RecoveryError, begin_attempt,
    find_committed_revision, finish_attempt, mark_interrupted_attempts, read_exchanges,
    read_journal, record_exchange, sha256_hex,
};
pub use snapshot_reader::{AbilityRow, SnapshotError, read_ability_loadout, read_world_snapshot};
pub use snapshots::{
    DEFAULT_SNAPSHOT_KEEP, SNAPSHOT_DB_FILE, SNAPSHOT_FORMAT_VERSION, SNAPSHOT_MANIFEST_FILE,
    SnapshotError as SaveSnapshotError, SnapshotFile, SnapshotInfo, SnapshotManifest,
    create_snapshot, integrity_check, list_snapshots, pre_migration_snapshot, prune_snapshots,
    read_schema_version, restore_snapshot_to_new_save, sha256_bytes, verify_snapshot,
};
pub use starter_kit::{
    DEFAULT_PLAYER_AGE, STARTER_ABILITIES, StarterAbility, ensure_starter_kit,
    grant_starter_abilities,
};
pub use trace_retention::{
    GAMEPLAY_RAW_KEEP_TURNS, NON_GAMEPLAY_RAW_MAX_BYTES, NON_GAMEPLAY_RAW_MAX_EXCHANGES,
    RetentionError, RetentionReport, enforce_retention,
};
pub use turn_commit::{TurnCommitError, commit_turn_transaction};
pub use turn_rewind::{
    BRANCH_KIND_BEFORE_TURN_CHOICE, BRANCH_OPERATION_SETTING, BranchOutcome, BranchRequest,
    RetryInput, RewindError, RewindTarget, create_branch_save, read_rewind_target,
    retry_turn_input,
};
pub use user_notes_store::{
    Bookmark, BookmarkAnchor, MISREAD_ISSUE_KINDS, MisreadReport, MysteryClue, MysteryQuestion,
    RecapViewState, USER_NOTES_DB_FILE, USER_NOTES_SCHEMA_VERSION, UserNotesError,
    clone_user_notes_with_new_save_id, delete_bookmark, get_bookmark, insert_bookmark,
    insert_misread_report, insert_mystery_clue, insert_mystery_question, list_bookmarks,
    list_misread_reports, list_mystery_clues, list_mystery_questions,
    open_in_memory_user_notes_connection, open_user_notes_connection, open_user_notes_for_save,
    read_recap_view_state, record_recap_dismissed, record_recap_opened,
    set_mystery_question_status, update_bookmark, user_notes_schema_version,
};
