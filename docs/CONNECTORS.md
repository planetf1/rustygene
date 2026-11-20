# Connectors: External Data Sources for Search & Match

RustyGene can query **external data sources** ("connectors") to find candidate
matches for people and places in your tree, and can push those candidates into
the **staging queue** for human review. Connectors never write to the tree
directly — every external claim lands as a `Proposed` assertion with full
provenance and must be approved by a human before it becomes part of the
record.

---

## Two connector roles

Connectors come in two roles, and the type system distinguishes them via
`ConnectorInfo.capabilities` (`SearchPerson`, `SearchPlace`, `TreeLink`):

| Role | What it does | Connectors today | Where results go |
|------|--------------|------------------|------------------|
| **Search / match** | Query records or places for candidates; deterministic scoring | `freeuk`, `wikidata`, `postcodes`, `usgs`, `familysearch` (person search) | `POST /connectors/{name}/search` → hits → `POST /connectors/{name}/stage` → staging proposals |
| **Tree link / import** | Fetch an external tree fragment (a person + relatives), link it to a local entity, and/or stage its people as new entities | `familysearch` (`TreeLink`) | `POST /connectors/{name}/link` → `TreeFragment` (+ optional staged `external_ref`); `POST /connectors/{name}/import` → one **new-entity** staging proposal per person |

- **Link** = stage an `external_ref` assertion (`{connector, external_id, url}`)
  on an existing entity, with the same Source/Citation provenance as staged
  search hits.
- **Import** = stage one `new_entity` proposal per fragment person
  (`proposal_kind = "new_entity"` in the staging queue, payload =
  `{data: <entity json>, extra_assertions: [...]}`). Approving the proposal
  creates the entity with that id, records its primary name/gender as
  confirmed assertions, and attaches the extra assertions as proposals.
  With `link_entity_id`, the fragment root is linked to that entity instead
  of being imported. Bulk GEDCOM import from disk stays a manual
  import/export feature, not a connector.

Search-only connectors simply don't list `TreeLink`; `/link` and `/import`
return 400.

---

## Design principles

1. **Deterministic first.** The scoring pipeline (soundex + token overlap +
   year proximity + place hints) is pure, testable, and explainable. No LLM is
   required for search/match to work.
2. **Staging-only writes.** A connector hit is converted into staging proposals
   attributed to `connector:<name>`. Nothing is auto-promoted.
3. **Provenance always.** Staging a hit creates (or reuses) a `Source` named
   `"<connector> (external connector)"` and a `Citation` pointing at the
   external record (volume/page from the payload, entry = `label [external_id]`,
   URL in the citation note). Every staged assertion references that citation.
4. **Fixture-testable.** All HTTP goes through a `Transport` enum
   (`Live(reqwest)` / `Fixture(dir)`), so tests replay recorded JSON responses
   from disk — no network, no flakiness, no secrets.
5. **Opt-in.** Connectors are configured by environment variables; with none
   set, the registry is empty (or holds disabled placeholders) and the API
   returns empty lists / 400s.

---

## Architecture

```
crates/connectors/                 new crate (rustygene-connectors)
├── src/lib.rs                     Connector trait, ConnectorRegistry, Transport,
│                                  PersonQuery/PlaceQuery, MatchHit/PlaceHit,
│                                  SuggestedAssertion, TreeFragment,
│                                  ConnectorCapability, ConnectorError
├── src/scoring.rs                 soundex, name/year scoring, combine()
├── src/freeuk.rs                  Free* sidecar-index connector (SQLite)
├── src/wikidata.rs                Wikidata SPARQL connector
├── src/postcodes.rs               postcodes.io connector (UK postcodes/places)
├── src/usgs.rs                    USGS GNIS connector (USA places)
└── src/familysearch.rs            FamilySearch connector (search + tree link)

crates/api/src/routes/connectors.rs
├── GET  /api/v1/connectors                 list connectors + capabilities/status
├── POST /api/v1/connectors/{name}/search   {entity_type: person|place, ...}
├── POST /api/v1/connectors/{name}/stage    {entity_id, entity_type, hit}
│                                           → staging proposals (201)
├── POST /api/v1/connectors/{name}/link     {external_id, generations, entity_id?}
│                                           → TreeFragment (+ staged external_ref)
└── POST /api/v1/connectors/{name}/import   {external_id, generations, link_entity_id?}
                                            → new-entity staging proposals (201)
```

### New-entity staging proposals

Migration `V006` adds `proposal_kind` (`field` | `new_entity`) to
`staging_queue`. `submit_new_entity_proposal` allocates the proposed entity
id up-front; accepting the proposal (`POST /api/v1/staging/{id}/approve`)
creates the entity row in the same transaction and attaches the payload's
`extra_assertions`.

### The `Connector` trait

```rust
#[async_trait]
pub trait Connector: Send + Sync {
    fn info(&self) -> ConnectorInfo;          // name, kind, enabled, capabilities, description
    async fn search_person(&self, q: &PersonQuery) -> Result<Vec<MatchHit>, ConnectorError>;
    async fn search_place(&self, q: &PlaceQuery) -> Result<Vec<PlaceHit>, ConnectorError>;
    // Tree link/import role (default: Ok(None) = not supported):
    async fn fetch_tree_fragment(&self, external_id: &str, generations: u8)
        -> Result<Option<TreeFragment>, ConnectorError>;
}
```

`ConnectorRegistry` holds `Arc<dyn Connector>` keyed by lowercase name
(case-insensitive lookup). `ConnectorRegistry::from_env()` builds the default
set from environment variables (see below); `from_env_with_transport(t)` /
`new(vec![...])` allow tests to inject fixtures.

### Scoring pipeline (`scoring.rs`)

Deterministic, shared by all record connectors:

- **name_score** — soundex equality (1.0/0.6) combined with token-set overlap
  (Jaccard over given-name tokens).
- **year_score** — 1.0 within ±1 year, decaying to 0 at ±10 years; 0.5 when
  the query has no year.
- **place_score** — substring/country match against district or place hints.
- **combine** — weighted sum, default `0.55*name + 0.30*year + 0.15*place`.

Hits below a threshold (currently 0.35 for records) are dropped; top 25 are
returned. Each hit carries `suggested_assertions` (field + value + confidence
= `0.5 * score`, capped 0.9) which the `/stage` endpoint turns into proposals.

### Staging flow

```
POST /connectors/{name}/stage {entity_id, entity_type, hit}
  → find-or-create Source "<name> (external connector)"
  → create Citation (entry = "label [external_id]", volume/page from payload)
  → for each suggested assertion:
        JsonAssertion { status: Proposed, evidence: Indirect,
                        confidence: min(0.95, hit.confidence),
                        source_citations: [that citation],
                        proposed_by: Agent("connector:<name>") }
  → storage.submit_staging_proposal(...)   → 201 {staged: [{field, proposal_id}]}
```

The staging review UI then shows these like any other proposal; approving one
applies the assertion to the entity with the citation attached.

---

## Built-in connectors

| Connector    | Kind    | Data                                   | Auth/cost | Config |
|--------------|---------|----------------------------------------|-----------|--------|
| `freeuk`     | Records | FreeBMD/FreeCEN/FreeREG CSV exports in a local sidecar SQLite index (UK+Ireland) | free (you download the CSVs) | `RUSTYGENE_CONNECTOR_FREEUK_INDEX=<path.db>` |
| `wikidata`   | Tree    | Wikidata SPARQL (people + places, worldwide incl. USA) | free, no key | always on (live) |
| `postcodes`  | Places  | postcodes.io (UK postcode lookup + place search) | free, no key, rate-limited | always on (live) |
| `usgs`       | Places  | USGS GNIS / National Map Gazetteer (USA place names → county/state/lat-long) | free, no key | always on (live) |
| `nominatim`  | Places  | OpenStreetMap Nominatim (worldwide place search → lat/long, OSM link) | free, no key, 1 req/s policy | always on (live) |
| `familysearch` | Tree  | FamilySearch tree person search (birth/death date+place) | free API key, rate-limited | `RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY=<key>` (else shows as disabled placeholder) |
| `wikitree`   | Tree    | WikiTree person search — millions of profiles incl. ordinary people, strong UK/US | free appId (read-only API, no secret), rate-limited | `RUSTYGENE_CONNECTOR_WIKITREE_APP_ID=<appId>` / Settings (else disabled placeholder) |

## Configuration: Settings UI + config file

Credentials and paths live in **`~/.rustygene/config.json`** (override the
location with `RUSTYGENE_CONFIG`), written with **0600** permissions:

```json
{
  "connectors": {
    "familysearch_key": "…",
    "wikitree_app_id": "myAppId",
    "freeuk_index": "/home/you/.rustygene/freeuk-index.db",
    "disabled": ["usgs"]
  }
}
```

- Edit it in the app: **Settings** page (`/settings`) lists connectors with
  their capabilities/status and saves keys/paths via
  `GET`/`PUT /api/v1/connectors/config`. API responses are **masked** — key
  values are never returned.
- Environment variables still work and **win over the file**:
  `RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY`, `RUSTYGENE_CONNECTOR_WIKITREE_APP_ID`,
  `RUSTYGENE_CONNECTOR_FREEUK_INDEX`, `RUSTYGENE_CONNECTORS_DISABLED=freeuk,usgs`.
- After a config change the registry is rebuilt immediately (no restart).

### Free* sidecar index (`freeuk`)

FreeBMD/FreeCEN/FreeREG publish free CSV downloads of UK/Ireland civil
registrations. Because they are bulk files rather than an API, the connector
uses a **sidecar SQLite index** you build once:

```bash
# one-time: build the index from downloaded CSVs
rustygene-freeuk-ingest \
    --db ~/.rustygene/freeuk-index.db \
    --csv births.csv --source freebmd \
    --csv deaths.csv --source freereg
```

(or from Rust: `freeuk::build_index(db_path, &[(csv_path, source)])`).
CSV header (order-independent): `source,event,surname,given,year,district,volume,page`.
Set `RUSTYGENE_CONNECTOR_FREEUK_INDEX` to that DB path to enable the
connector. Searches score against surname/given/year/district/volume/page and
suggest `name` and `<event>_year` assertions with the volume/page kept in the
hit payload so staged citations point at the exact register page.

---

## Geographic source priorities (roadmap)

Primary focus is **UK + Ireland**, with **USA** included (see below). France is
only a one-off (one relative) and is covered by the INSEE décès file.

### UK / Ireland

| Priority | Source | What it gives | Access |
|----------|--------|---------------|--------|
| 1 | FreeBMD / FreeCEN / FreeREG (sidecar index, built above) | UK&I civil BMD indexes 1837–1983 | free CSV download |
| 2 | FamilySearch tree API (**built**, keyed) + WikiTree API (**built**, free appId) | shared-tree person records, hints, profiles incl. ordinary people | free key / free appId |
| 3 | Wikidata SPARQL (built) | notable people, places | free |
| 4 | The National Archives Discovery API | UK archive catalogue references | free API key (`RUSTYGENE_CONNECTOR_TNA_KEY`) |
| 5 | postcodes.io (built) + ONS Postcode Directory | UK place/postcode resolution | free |
| 6 | data.gov.ie / GRO Ireland + Logainm (placenames) | Ireland records & Irish placenames | free |

### USA

| Priority | Source | What it gives | Access |
|----------|--------|---------------|--------|
| 1 | USGS GNIS via The National Map Gazetteer (**built**, `usgs`) | USA place names → county, state, lat/long | free, no key (ArcGIS REST) |
| 2 | FamilySearch tree API (**built**, keyed) — worldwide, strong US coverage | US person records in the shared tree | free API key |
| 3 | Wikidata SPARQL (built) | notable US people/places | free |
| 4 | Census Bureau API (incl. the public-domain **1940 census**) | US census person records | free API key (`api.data.gov` signup) |
| 5 | NARA Catalog API | US federal archive/holdings references (incl. census schedules, military) | free API key (`api.data.gov` signup) |
| 6 | Library of Congress — Chronicling America / loc.gov APIs | US newspapers & photo collections | free, key optional |

### France (one-off)

| Source | What it gives | Access |
|--------|---------------|--------|
| INSEE "Fichier des décès" (data.gouv.fr) | France décès records — one relative | free bulk file |

Note: `PlaceQuery.region` carries a sub-country hint (US state code for `usgs`,
county for UK connectors) so the same search API serves all geographies.

Most commercial sources (Ancestry, Findmypast, MyHeritage, Geneanet…) either
charge subscription fees or do not offer sensible programmatic API access, so
they are intentionally **not** connector targets; users can still paste links
as citations manually. Everything built so far is free: keyless (wikidata,
postcodes.io, USGS GNIS, Nominatim), free key (FamilySearch), or free bulk
download (Free*, INSEE). Place coverage by geography: `postcodes` = UK
postcodes/places, `usgs` = USA, `nominatim` = worldwide (incl. Ireland/France),
`wikidata` = worldwide places too.

---

## LLM augmentation — documented as a *later, optional* phase

LLM use is deliberately **not** part of the first connector pass. When added,
it must follow these rules:

- **Staging-only.** LLM output may only ever create staging proposals (low
  confidence, `evidence: Indirect`, `proposed_by: Agent("llm:...")`). It must
  never auto-promote into the tree.
- **Three modes, all opt-in via env config** (e.g. an OpenAI-compatible
  endpoint + model + API key):
  1. **Background augmentation** — after a deterministic search, ask the LLM
     to re-rank/annotate hits and suggest additional assertions.
  2. **Future-match hunting** — nightly/periodic sweep of connectors for new
     candidate matches on people with open research questions.
  3. **Synchronous assistant** — user-invoked: "help me clean up these
     matches", "find new sources for this person", validation of staged items.
- **Deterministic core stays authoritative.** Scores from `scoring.rs` are
  never overwritten by LLM guesses; LLM suggestions are additional proposals.

---

## Testing

- Unit tests: `crates/connectors/src/scoring.rs` (soundex/scoring math).
- Integration tests with **fixture transport** (no network):
  `crates/connectors/tests/connectors_test.rs` + `tests/fixtures/`
  (`freeuk_sample.csv`, `wikidata/__default__.json`, `postcodes-*/__default__.json`).
  In fixture mode each URL maps to `<dir>/<sanitized-url>.json`, falling back
  to `__default__.json`.
- API tests: `crates/api/tests/connectors_test.rs` — list/search/stage against
  an in-memory SQLite backend with a fixture-registry connector; asserts the
  staged proposals carry `connector:wikidata` provenance.

To record new fixtures against the live services, capture real responses into
`crates/connectors/tests/fixtures/<connector>/` and commit them (strip any
personal data).
