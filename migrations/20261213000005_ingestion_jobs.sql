-- One row per ingestion attempt (upload, MCP upload_document or inbox file).

CREATE TABLE ingestion_jobs (
    id                 bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    status             text NOT NULL DEFAULT 'queued'
                       CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
    source             text,
    original_filename  text,
    document_id        bigint REFERENCES documents (id) ON DELETE SET NULL,
    error              text,
    attempts           integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    created_at         timestamptz NOT NULL DEFAULT now(),
    started_at         timestamptz,
    finished_at        timestamptz,
    updated_at         timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT ingestion_jobs_failed_has_error CHECK (status <> 'failed' OR error IS NOT NULL)
);
CREATE INDEX ingestion_jobs_status_idx ON ingestion_jobs (status, created_at);
CREATE INDEX ingestion_jobs_document_id_idx ON ingestion_jobs (document_id);
CREATE TRIGGER ingestion_jobs_set_updated_at BEFORE UPDATE ON ingestion_jobs
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
