-- The optional server tokens currency. The ledger is the record of truth; currency_balances
-- is its materialized sum, updated in the same transaction as every ledger row. A balance is
-- never negative and each charge can be refunded or moved once (unique refund_of).
-- Amounts are signed: a debit is negative. Games carry the cost of one server.
ALTER TABLE games ADD COLUMN currency_cost BIGINT NOT NULL DEFAULT 1
    CHECK (currency_cost BETWEEN 0 AND 1000000);

CREATE TABLE currency_balances (
    user_id TEXT PRIMARY KEY NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    balance BIGINT NOT NULL CHECK (balance >= 0)
);

CREATE TABLE currency_transactions (
    id TEXT PRIMARY KEY NOT NULL,
    at TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN (
        'grant', 'create', 'delete_refund', 'ownership_transfer_out',
        'ownership_transfer_in', 'admin_adjust')),
    entity_type TEXT NOT NULL DEFAULT '' CHECK (length(entity_type) <= 32),
    entity_id TEXT NOT NULL DEFAULT '' CHECK (length(entity_id) <= 64),
    amount BIGINT NOT NULL CHECK (amount <> 0 AND amount BETWEEN -1000000 AND 1000000),
    refund_of TEXT REFERENCES currency_transactions (id),
    actor_id TEXT,
    note TEXT NOT NULL DEFAULT '' CHECK (length(note) <= 256)
);

CREATE INDEX currency_transactions_user ON currency_transactions (user_id, at);
CREATE INDEX currency_transactions_entity ON currency_transactions (entity_type, entity_id);
CREATE UNIQUE INDEX currency_transactions_refund_of ON currency_transactions (refund_of)
    WHERE refund_of IS NOT NULL;
