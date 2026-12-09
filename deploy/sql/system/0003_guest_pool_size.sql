-- A missing value uses the default in the environment document.
ALTER TABLE registry.env ADD COLUMN guest_pool_size integer CHECK (guest_pool_size > 0);
