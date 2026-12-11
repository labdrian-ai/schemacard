-- The acme shop: a small, fictional online store used by the schemacard quickstart.
-- Rebuild examples/acme.db with:  sqlite3 examples/acme.db < examples/acme.sql
PRAGMA foreign_keys = ON;

DROP VIEW IF EXISTS order_totals;
DROP TABLE IF EXISTS order_items;
DROP TABLE IF EXISTS orders;
DROP TABLE IF EXISTS products;
DROP TABLE IF EXISTS customers;

CREATE TABLE customers (
    id          INTEGER PRIMARY KEY,
    email       TEXT    NOT NULL UNIQUE,
    full_name   TEXT    NOT NULL,
    country     TEXT    NOT NULL DEFAULT 'US',
    created_at  TEXT    NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE products (
    id           INTEGER PRIMARY KEY,
    sku          TEXT    NOT NULL UNIQUE,
    name         TEXT    NOT NULL,
    price_cents  INTEGER NOT NULL CHECK (price_cents >= 0),
    active       INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE orders (
    id           INTEGER PRIMARY KEY,
    customer_id  INTEGER NOT NULL REFERENCES customers (id),
    status       TEXT    NOT NULL DEFAULT 'pending'
                 CHECK (status IN ('pending', 'paid', 'shipped', 'cancelled')),
    placed_at    TEXT    NOT NULL
);

CREATE TABLE order_items (
    order_id          INTEGER NOT NULL REFERENCES orders (id),
    product_id        INTEGER NOT NULL REFERENCES products (id),
    quantity          INTEGER NOT NULL CHECK (quantity > 0),
    unit_price_cents  INTEGER NOT NULL,
    PRIMARY KEY (order_id, product_id)
);

CREATE INDEX orders_customer_id ON orders (customer_id);

CREATE VIEW order_totals AS
SELECT o.id AS order_id,
       o.customer_id,
       SUM(i.quantity * i.unit_price_cents) AS total_cents
FROM orders o
JOIN order_items i ON i.order_id = o.id
GROUP BY o.id, o.customer_id;

INSERT INTO customers (id, email, full_name, country, created_at) VALUES
    (1, 'ada@example.com',   'Ada Fernsby',   'US', '2026-01-04 10:12:00'),
    (2, 'bruno@example.com', 'Bruno Kalt',    'DE', '2026-02-11 08:40:00'),
    (3, 'chen@example.com',  'Chen Wu',       'CA', '2026-03-22 17:05:00'),
    (4, 'dina@example.com',  'Dina Okafor',   'GB', '2026-05-30 12:00:00');

INSERT INTO products (id, sku, name, price_cents, active) VALUES
    (1, 'MUG-01',  'Acme coffee mug',      1200, 1),
    (2, 'TEE-01',  'Acme t-shirt',         2500, 1),
    (3, 'CAP-01',  'Acme cap',             1800, 1),
    (4, 'BAG-01',  'Acme tote bag',        1500, 0);

INSERT INTO orders (id, customer_id, status, placed_at) VALUES
    (1, 1, 'shipped',   '2026-06-01 09:30:00'),
    (2, 2, 'paid',      '2026-06-03 14:10:00'),
    (3, 1, 'pending',   '2026-06-07 19:45:00'),
    (4, 3, 'cancelled', '2026-06-08 11:20:00'),
    (5, 4, 'shipped',   '2026-06-09 16:00:00');

INSERT INTO order_items (order_id, product_id, quantity, unit_price_cents) VALUES
    (1, 1, 2, 1200),
    (1, 2, 1, 2500),
    (2, 3, 1, 1800),
    (3, 2, 2, 2500),
    (3, 4, 1, 1500),
    (4, 1, 1, 1200),
    (5, 3, 3, 1800);
