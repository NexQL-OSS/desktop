-- The demo shop loaded by "Try the demo DB" on the welcome page, into a new
-- `nexql_demo` database. Same shape as the screenshot seed in
-- .github/workflows/ci.yml, smaller. One transaction: a failure leaves an
-- empty database, never half a shop.
BEGIN;
CREATE SCHEMA billing;
CREATE TABLE customers (
  id      serial PRIMARY KEY,
  name    text NOT NULL,
  country text NOT NULL
);
CREATE TABLE orders (
  id          serial PRIMARY KEY,
  customer_id integer NOT NULL REFERENCES customers (id),
  total       numeric(10, 2) NOT NULL,
  status      text NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX orders_status_idx ON orders (status);
CREATE TABLE billing.invoices (
  id       serial PRIMARY KEY,
  order_id integer NOT NULL REFERENCES orders (id),
  amount   numeric(10, 2) NOT NULL
);
INSERT INTO customers (name, country)
  SELECT 'Customer ' || n, (ARRAY['US', 'DE', 'FR', 'JP', 'BR', 'IN'])[1 + n % 6]
  FROM generate_series(1, 500) AS n;
INSERT INTO orders (customer_id, total, status, created_at)
  SELECT 1 + n % 500, round((random() * 500)::numeric, 2),
         (ARRAY['paid', 'paid', 'paid', 'pending', 'refunded'])[1 + n % 5],
         now() - (n % 365) * interval '1 day'
  FROM generate_series(1, 5000) AS n;
INSERT INTO billing.invoices (order_id, amount)
  SELECT id, total FROM orders WHERE status = 'paid';
COMMIT;
ANALYZE;
