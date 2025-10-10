/// The action type (SQL operation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Action {
    /// SELECT query.
    Get,
    /// COUNT query.
    Cnt,
    /// UPDATE statement.
    Set,
    /// DELETE statement.
    Del,
    /// INSERT statement.
    Add,
    /// Code generation.
    Gen,
    /// CREATE TABLE.
    Make,
    /// DROP TABLE.
    Drop,
    /// ALTER TABLE (add column).
    Mod,
    /// UPSERT / ON CONFLICT … DO UPDATE.
    Over,
    /// CTE / WITH clause.
    With,
    /// CREATE INDEX.
    Index,
    /// DROP INDEX.
    DropIndex,
    /// ALTER TABLE (generic).
    Alter,
    /// ALTER TABLE … ADD CONSTRAINT … CHECK.
    AlterAddConstraint,
    /// ALTER TABLE … DROP CONSTRAINT.
    AlterDropConstraint,
    /// ALTER TABLE … DROP COLUMN.
    AlterDrop,
    /// ALTER TABLE … ALTER COLUMN TYPE.
    AlterType,
    /// BEGIN TRANSACTION.
    TxnStart,
    /// COMMIT.
    TxnCommit,
    /// ROLLBACK.
    TxnRollback,
    /// Bulk INSERT / COPY.
    Put,
    /// DROP COLUMN.
    DropCol,
    /// ALTER TABLE … RENAME COLUMN.
    RenameCol,
    /// JSON_TABLE. SQL preview only: `to_sql` renders it, the native
    /// PostgreSQL encoder rejects it (no typed table source to bind,
    /// RLS-scope or policy-check). Execute it as raw SQL.
    JsonTable,
    /// COPY … TO STDOUT.
    Export,
    /// TRUNCATE TABLE.
    Truncate,
    /// EXPLAIN.
    Explain,
    /// EXPLAIN ANALYZE.
    ExplainAnalyze,
    /// LOCK TABLE.
    Lock,
    /// CREATE MATERIALIZED VIEW.
    CreateMaterializedView,
    /// REFRESH MATERIALIZED VIEW.
    RefreshMaterializedView,
    /// DROP MATERIALIZED VIEW.
    DropMaterializedView,
    /// LISTEN (async notifications).
    Listen,
    /// NOTIFY (async notifications).
    Notify,
    /// UNLISTEN (async notifications).
    Unlisten,
    /// SAVEPOINT.
    Savepoint,
    /// RELEASE SAVEPOINT.
    ReleaseSavepoint,
    /// ROLLBACK TO SAVEPOINT.
    RollbackToSavepoint,
    /// CREATE VIEW.
    CreateView,
    /// DROP VIEW.
    DropView,
    /// Full-text or vector search.
    Search,
    /// INSERT … ON CONFLICT DO UPDATE.
    Upsert,
    /// PostgreSQL MERGE.
    Merge,
    /// Cursor-based scrolling.
    Scroll,
    /// Create vector collection (Qdrant).
    CreateCollection,
    /// Delete vector collection (Qdrant).
    DeleteCollection,
    /// CREATE FUNCTION.
    CreateFunction,
    /// DROP FUNCTION.
    DropFunction,
    /// CREATE TRIGGER.
    CreateTrigger,
    /// DROP TRIGGER.
    DropTrigger,
    /// CREATE EXTENSION.
    CreateExtension,
    /// DROP EXTENSION.
    DropExtension,
    /// COMMENT ON.
    CommentOn,
    /// CREATE SEQUENCE.
    CreateSequence,
    /// DROP SEQUENCE.
    DropSequence,
    /// ALTER SEQUENCE (options in `columns`, e.g. `owned_by table.column`).
