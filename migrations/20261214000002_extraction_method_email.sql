-- Email messages (.eml) are parsed by the email extractor: a method of their own.

ALTER TABLE documents DROP CONSTRAINT documents_extraction_method_check;
ALTER TABLE documents ADD CONSTRAINT documents_extraction_method_check
    CHECK (extraction_method IN ('anydoc', 'ocr', 'email', 'none'));
