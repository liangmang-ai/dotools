DELETE FROM idempotency_records WHERE julianday(created_at) < julianday('now', '-30 days');
DELETE FROM audit_logs WHERE julianday(created_at) < julianday('now', '-180 days');
DELETE FROM plugin_drafts
WHERE julianday(expires_at) < julianday('now')
  AND locked = 0 AND user_taken_over = 0
  AND NOT EXISTS (SELECT 1 FROM approvals a
                  WHERE a.plugin_id = plugin_drafts.plugin_id AND a.status = '"pending"');

-- Keep the latest 20 revision rows and 20 physical snapshots per plugin.
-- A status change advances the revision but points at the previous snapshot.
-- Preserve the original row for every retained file, since orphan cleanup
-- derives file locations from plugin ID and revision after profile moves.
WITH recent AS (
    SELECT plugin_id, revision,
           row_number() OVER (PARTITION BY plugin_id ORDER BY revision DESC) AS position
    FROM plugin_revisions
), keep(plugin_id, revision) AS (
    SELECT plugin_id, revision FROM recent WHERE position <= 20
    UNION SELECT id, active_revision FROM plugins
    UNION SELECT id, latest_revision FROM plugins
    UNION SELECT plugin_id, base_revision FROM plugin_drafts WHERE base_revision IS NOT NULL
    UNION SELECT plugin_id, base_revision FROM approvals WHERE status = '"pending"' AND base_revision IS NOT NULL
    UNION SELECT plugin_id, target_revision FROM approvals WHERE status = '"pending"'
), files AS (
    SELECT plugin_id, snapshot_path, min(revision) AS original,
           row_number() OVER (PARTITION BY plugin_id ORDER BY min(revision) DESC) AS position
    FROM plugin_revisions GROUP BY plugin_id, snapshot_path
)
DELETE FROM plugin_revisions
WHERE (plugin_id, revision) NOT IN (
    SELECT plugin_id, revision FROM keep
    UNION SELECT plugin_id, original FROM files
          WHERE position <= 20 OR (plugin_id, snapshot_path) IN (
              SELECT plugin_id, snapshot_path FROM plugin_revisions JOIN keep USING (plugin_id, revision)
          )
);
