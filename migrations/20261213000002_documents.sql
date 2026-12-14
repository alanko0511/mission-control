-- Documents: one row per distinct original file (deduplicated by content hash).

CREATE TABLE documents (
    id                 bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Lowercase hex SHA-256 of the original bytes; the dedupe key.
    sha256             text NOT NULL UNIQUE CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    -- Path of the original relative to ORIGINALS_DIR (never absolute).
    file_ref           text NOT NULL UNIQUE CHECK (file_ref <> '' AND left(file_ref, 1) <> '/'),
    mime               text NOT NULL,
    original_filename  text NOT NULL,
    size_bytes         bigint NOT NULL CHECK (size_bytes >= 0),
    title              text,
    correspondent      text,
    doc_type           text,
    doc_date           date,
    owner_id           bigint REFERENCES people (id) ON DELETE SET NULL,
    -- Array of {"label", "amount" (decimal string), "currency"} objects.
    amounts            jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(amounts) = 'array'),
    tags               text[] NOT NULL DEFAULT '{}',
    markdown           text,
    extraction_method  text NOT NULL DEFAULT 'none'
                       CHECK (extraction_method IN ('anydoc', 'ocr', 'none')),
    extraction_status  text NOT NULL DEFAULT 'pending'
                       CHECK (extraction_status IN ('pending', 'succeeded', 'failed', 'unsupported')),
    extraction_error   text,
    -- Who supplied the document: a bot token name, "ui" or "inbox".
    source             text,
    extra              jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(extra) = 'object'),
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX documents_doc_date_idx ON documents (doc_date);
CREATE INDEX documents_correspondent_idx ON documents (correspondent);
CREATE INDEX documents_doc_type_idx ON documents (doc_type);
CREATE INDEX documents_owner_id_idx ON documents (owner_id);
CREATE INDEX documents_tags_idx ON documents USING gin (tags);
CREATE TRIGGER documents_set_updated_at BEFORE UPDATE ON documents
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
