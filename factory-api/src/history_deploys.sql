-- Healthy component deploys on factory-gpu, read from factory-deploy's
-- /var/lib/factory-deploy/deploys.jsonl, for the charts' deploy markers. Kept indefinitely:
-- a few rows per deploy.
CREATE TABLE deploy_events (
    component TEXT NOT NULL CHECK(component <> ''),
    sha TEXT NOT NULL CHECK(length(sha) = 40 AND sha NOT GLOB '*[^0-9a-f]*'),
    deployed_at_ms INTEGER NOT NULL CHECK(deployed_at_ms >= 0),
    PRIMARY KEY (component, deployed_at_ms)
) STRICT;
CREATE INDEX deploy_events_at ON deploy_events(deployed_at_ms);
