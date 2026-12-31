# Import Target Preflight

Before reading or writing the first batch, the importer now checks that every
selected target column exists, every selected target type is supported by the
canonical readback decoder, and the target primary-key columns match the
reviewed SQLite PK order exactly.

Supported target UDTs at this stage are int2/int4/int8, float4/float8,
text/varchar/bpchar/name and bytea. NUMERIC, boolean, temporal, UUID, JSON,
arrays, enums and custom types fail closed before any target data is written.
