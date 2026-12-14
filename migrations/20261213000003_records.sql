-- Structured records: transactions, balances, bills, usage, orders, tax room.

CREATE TABLE records (
    id            bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind          text NOT NULL
                  CHECK (kind IN ('transaction', 'balance', 'bill', 'usage', 'order', 'tax_room')),
    -- Producer of the record (e.g. a bot or importer name). Together with
    -- external_id it makes upserts idempotent.
    source        text NOT NULL CHECK (btrim(source) <> ''),
    external_id   text NOT NULL CHECK (btrim(external_id) <> ''),
    occurred_on   date NOT NULL,
    amount        numeric(19, 4),
    currency      text CHECK (currency ~ '^[A-Z]{3}$'),
    account_id    bigint REFERENCES accounts (id) ON DELETE SET NULL,
    document_id   bigint REFERENCES documents (id) ON DELETE SET NULL,
    counterparty  text,
    description   text,
    data          jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(data) = 'object'),
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    UNIQUE (source, external_id),
    CONSTRAINT records_amount_has_currency CHECK (amount IS NULL OR currency IS NOT NULL)
);
CREATE INDEX records_kind_occurred_on_idx ON records (kind, occurred_on);
CREATE INDEX records_occurred_on_idx ON records (occurred_on);
CREATE INDEX records_account_id_idx ON records (account_id);
CREATE INDEX records_document_id_idx ON records (document_id);
CREATE INDEX records_counterparty_idx ON records (counterparty);
CREATE TRIGGER records_set_updated_at BEFORE UPDATE ON records
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
