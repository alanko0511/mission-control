-- Optional period a record covers (billing period, usage period, statement
-- period). occurred_on stays the single date used for sorting.

ALTER TABLE records
    ADD COLUMN period_start date,
    ADD COLUMN period_end   date,
    ADD CONSTRAINT records_period_order
        CHECK (period_start IS NULL OR period_end IS NULL OR period_start <= period_end);
CREATE INDEX records_period_idx ON records (period_start, period_end);
