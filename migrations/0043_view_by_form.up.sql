-- Migration 43: what another account of a share views follows the share
-- itself (`claim_grants.access` and `grant_forms`, migration 40), so the
-- choice beside it (migration 38) goes. It refuses, changing nothing, where
-- the owner of a live share made that choice: it never goes unseen. `grant_audit.action` still
-- takes 'returns_view', the word of the lines there may be.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_grants IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM claim_grants g
               JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
               JOIN tin_claims gc ON gc.id = g.grantee_claim_id
                    AND gc.status IN ('unverified', 'pending', 'needs_fix', 'approved')
               WHERE g.returns_view <> 'none' AND g.revoked_at IS NULL AND g.left_at IS NULL) THEN
        RAISE EXCEPTION 'refusing: an owner chose which returns a share shows. Share those forms first, or set the choice to none.';
    END IF;
END
$$;

ALTER TABLE claim_grants DROP COLUMN returns_forms, DROP COLUMN returns_view;
