DO $$
DECLARE item TEXT;
BEGIN
    FOREACH item IN ARRAY ARRAY['native_runtime_telemetry','native_moe_layer_telemetry']
    LOOP
        EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON telemetry.%I',item);
        EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON telemetry.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',item);
        EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON telemetry.%I',item);
        EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON telemetry.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',item);
    END LOOP;
END $$;
