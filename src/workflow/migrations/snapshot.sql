-- Keep row counts and definitions in the same snapshot. Count each physical
-- table once, including partition children. Refuse partial counts under RLS.
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL search_path = pg_catalog;
SET LOCAL row_security = off;
CREATE TEMP TABLE factory_counts (relation text PRIMARY KEY, n bigint) ON COMMIT DROP;
DO $counts$
DECLARE t record;
BEGIN
  FOR t IN
    SELECT format('%I.%I', s.nspname, c.relname) AS tab
    FROM pg_class c JOIN pg_namespace s ON c.relnamespace = s.oid
    WHERE s.nspname !~ '^pg_' AND s.nspname <> 'information_schema'
      AND c.relkind IN ('r','p','m')
  LOOP
    EXECUTE format('INSERT INTO pg_temp.factory_counts SELECT %L, count(*) FROM ONLY %s', t.tab, t.tab);
  END LOOP;
END $counts$;

-- Compare logical definitions. OIDs, physical file names, dropped column slots
-- and sequence positions can legitimately differ after reversing a migration.
WITH spaces AS (
  SELECT oid, nspname FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema'
), relations AS (
  SELECT c.*, format('%I.%I', s.nspname, c.relname) AS tab
  FROM pg_class c JOIN spaces s ON s.oid = c.relnamespace
), definitions(item) AS (
  SELECT json_build_array('schema', nspname)::text FROM spaces
  UNION ALL
  SELECT json_build_array('relation', tab, relkind, relpersistence, relrowsecurity,
    relforcerowsecurity, reloptions, relacl, relowner, pg_get_expr(relpartbound, oid),
    CASE WHEN relkind IN ('v','m') THEN pg_get_viewdef(oid)
         WHEN relkind IN ('i','I') THEN pg_get_indexdef(oid)
         WHEN relkind = 'p' THEN pg_get_partkeydef(oid) END)::text
  FROM relations
  UNION ALL
  SELECT json_build_array('column', r.tab,
    row_number() OVER (PARTITION BY r.oid ORDER BY a.attnum), a.attname,
    format_type(a.atttypid,a.atttypmod), a.attnotnull, a.attidentity, a.attgenerated,
    a.attcollation, pg_get_expr(d.adbin, d.adrelid))::text
  FROM relations r JOIN pg_attribute a ON a.attrelid = r.oid
    LEFT JOIN pg_attrdef d ON d.adrelid = r.oid AND d.adnum = a.attnum
  WHERE a.attnum > 0 AND NOT a.attisdropped
  UNION ALL
  SELECT json_build_array('constraint', r.tab, c.conname, pg_get_constraintdef(c.oid), c.convalidated)::text
  FROM pg_constraint c JOIN relations r ON r.oid = c.conrelid
  UNION ALL
  SELECT json_build_array('trigger', r.tab, pg_get_triggerdef(t.oid), t.tgenabled)::text
  FROM pg_trigger t JOIN relations r ON r.oid = t.tgrelid WHERE NOT t.tgisinternal
  UNION ALL
  SELECT json_build_array('policy', p)::text FROM pg_policies p
  UNION ALL
  SELECT json_build_array('function', pg_get_functiondef(p.oid))::text
  FROM pg_proc p JOIN spaces s ON s.oid = p.pronamespace WHERE p.prokind <> 'a'
  UNION ALL
  SELECT json_build_array('enum', t.typnamespace::regnamespace::text, t.typname,
    array_agg(e.enumlabel ORDER BY e.enumsortorder))::text
  FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid
  GROUP BY t.typnamespace,t.typname
  UNION ALL
  SELECT json_build_array('sequence', r.tab, q.seqstart, q.seqincrement, q.seqmin, q.seqmax, q.seqcache, q.seqcycle)::text
  FROM pg_sequence q JOIN relations r ON r.oid = q.seqrelid
)
SELECT json_build_object('schema', (SELECT json_agg(item ORDER BY item COLLATE "C") FROM definitions),
  'rows', COALESCE((SELECT json_object_agg(relation,n) FROM pg_temp.factory_counts),'{}'::json));
