-- Back to migration 48. It refuses, changing nothing, while a certificate is
-- kept or an object of the store is left to delete: only these tables name
-- them. Run every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE cor_certificates, cor_pages, cor_years, cor_object_deletes IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM cor_certificates) OR EXISTS (SELECT 1 FROM cor_object_deletes) THEN
        RAISE EXCEPTION 'refusing to roll back: certificates are kept, or their files are left to delete. Go forward instead.';
    END IF;
END
$$;

DROP TABLE cor_years, cor_pages, cor_certificates, cor_object_deletes;
DROP FUNCTION cor_page_object_delete();

DELETE FROM _sqlx_migrations WHERE version = 49;
