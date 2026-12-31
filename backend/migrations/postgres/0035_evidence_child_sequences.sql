-- Give Evidence child rows database-generated identifiers. Existing imported IDs are preserved.
CREATE SEQUENCE IF NOT EXISTS evidence.retrieval_channel_hits_id_seq;
SELECT setval('evidence.retrieval_channel_hits_id_seq',
              GREATEST(COALESCE((SELECT MAX(id) FROM evidence.retrieval_channel_hits),0),1),
              COALESCE((SELECT MAX(id) FROM evidence.retrieval_channel_hits),0)>0);
ALTER TABLE evidence.retrieval_channel_hits
  ALTER COLUMN id SET DEFAULT nextval('evidence.retrieval_channel_hits_id_seq');
ALTER SEQUENCE evidence.retrieval_channel_hits_id_seq
  OWNED BY evidence.retrieval_channel_hits.id;

CREATE SEQUENCE IF NOT EXISTS evidence.retrieval_fallbacks_id_seq;
SELECT setval('evidence.retrieval_fallbacks_id_seq',
              GREATEST(COALESCE((SELECT MAX(id) FROM evidence.retrieval_fallbacks),0),1),
              COALESCE((SELECT MAX(id) FROM evidence.retrieval_fallbacks),0)>0);
ALTER TABLE evidence.retrieval_fallbacks
  ALTER COLUMN id SET DEFAULT nextval('evidence.retrieval_fallbacks_id_seq');
ALTER SEQUENCE evidence.retrieval_fallbacks_id_seq
  OWNED BY evidence.retrieval_fallbacks.id;
