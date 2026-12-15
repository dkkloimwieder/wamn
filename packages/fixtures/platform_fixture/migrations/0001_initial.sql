CREATE TABLE inventory.widget_maker (
    id uuid CONSTRAINT widget_maker_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    name text NOT NULL,
    edit_version int8 NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE inventory.changes_order (
    id uuid CONSTRAINT changes_order_id_pkey PRIMARY KEY,
    label text NOT NULL
);

CREATE TABLE inventory.changes_item (
    id uuid CONSTRAINT changes_item_id_pkey PRIMARY KEY,
    label text NOT NULL
);

CREATE TABLE inventory.changes_line (
    id uuid CONSTRAINT changes_line_id_pkey PRIMARY KEY,
    order_id uuid CONSTRAINT changes_line_order_id_fkey REFERENCES inventory.changes_order(id) ON DELETE SET NULL,
    item_id uuid CONSTRAINT changes_line_item_id_fkey REFERENCES inventory.changes_item(id) ON DELETE SET NULL,
    label text NOT NULL,
    enabled boolean NOT NULL DEFAULT true
);
CREATE INDEX changes_line_order_id_idx ON inventory.changes_line(order_id);
CREATE INDEX changes_line_item_id_idx ON inventory.changes_line(item_id);

CREATE VIEW inventory.changes_screen AS
SELECT line.id, line.order_id, line.item_id, line.label, line.enabled,
       orders.label AS order_label, item.label AS item_label
FROM inventory.changes_line AS line
JOIN inventory.changes_order AS orders ON orders.id = line.order_id
JOIN inventory.changes_item AS item ON item.id = line.item_id;

CREATE TABLE inventory.widget (
    id uuid CONSTRAINT widget_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    code text NOT NULL CONSTRAINT widget_code_key UNIQUE,
    note text,
    maker_id uuid
        CONSTRAINT widget_maker_id_fkey
        REFERENCES inventory.widget_maker (id),
    edit_version int4 NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT widget_code_check
        CHECK (code IN ('priority', 'standard'))
);

CREATE TABLE inventory.widget_tag (
    id uuid CONSTRAINT widget_tag_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    label text NOT NULL,
    edit_version int8 NOT NULL DEFAULT 1
);

CREATE TABLE inventory.numbered_label (
    id uuid CONSTRAINT numbered_label_id_pkey PRIMARY KEY DEFAULT uuidv7(),
    number text NOT NULL CONSTRAINT numbered_label_number_key UNIQUE,
    stock_id text NOT NULL,
    edit_version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP,
    created_by uuid NOT NULL
        CONSTRAINT numbered_label_created_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_by uuid NOT NULL
        CONSTRAINT numbered_label_updated_by_fkey
        REFERENCES platform."user" (id) ON DELETE RESTRICT
);

CREATE TABLE inventory.counter (
    id bigint GENERATED ALWAYS AS IDENTITY
        CONSTRAINT counter_id_pkey PRIMARY KEY,
    label text NOT NULL,
    edit_version int4 NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP
);
