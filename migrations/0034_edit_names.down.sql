-- Back to migration 33. docs/deploy.md ("Migration 34") has the whole
-- rollback. It refuses, changing nothing, while any line says a name was
-- corrected or a permission to do so was given or taken: the release before
-- cannot hold those lines, and they are the only record of it. Do not delete
-- or rewrite them to get past it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE accounts, account_audit IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    lines bigint := (SELECT count(*) FROM account_audit
                     WHERE action IN ('name_edited', 'edit_names_on', 'edit_names_off'));
BEGIN
    IF lines > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % account_audit line(s) are about names staff corrected, which the release before this one cannot hold. Go forward instead. docs/deploy.md (Migration 34) says what to do.', lines;
    END IF;
END $$;

ALTER TABLE account_audit DROP CONSTRAINT account_audit_action_check;
ALTER TABLE account_audit ADD CONSTRAINT account_audit_action_check
    CHECK (action IN ('banned', 'unbanned', 'role_changed', 'test_marked', 'test_unmarked', 'signed_out',
                      'app_signed_out', 'created', 'fixed_code_set', 'fixed_code_changed', 'fixed_code_cleared',
                      'deleted', 'pin_reset_verified'));
ALTER TABLE account_audit DROP COLUMN tin_masked;
ALTER TABLE accounts DROP COLUMN may_edit_names;

-- See 0011_tin_states.down.sql.
DELETE FROM _sqlx_migrations WHERE version = 34;
