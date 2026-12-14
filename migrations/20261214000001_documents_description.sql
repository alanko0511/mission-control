-- A short plain-text summary of what the document is about, written by the
-- uploader. Required by the API for new uploads, but nullable here: documents
-- stored before this migration (and inbox drops) have none until someone sets
-- it with `set_description` / `PATCH /api/documents/{id}`. No backfill.
-- Non-blank and at most 2000 characters, as `description::Description` enforces.

ALTER TABLE documents
    ADD COLUMN description text
        CONSTRAINT documents_description_check
        CHECK (description ~ '\S' AND char_length(description) <= 2000);
