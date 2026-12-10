-- A missing value uses the default in the environment document.
ALTER TABLE registry.env ADD COLUMN host_pods integer CHECK (host_pods > 0);
