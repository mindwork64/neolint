# Live compatibility result records

Store one JSON record per exact runtime/compiler build and target
configuration in this directory.

1. Copy `../run-record.template.json`.
2. Name the copy with the target and exact version, for example
   `opensim-yengine-0.9.3.1.json`.
3. Fill exact runtime/compiler/viewer versions, test date, configuration,
   matrix/fixture hashes and the observed result for every case.
4. Distinguish compile results from runtime results. Record OSSL region
   permissions separately; catalogue presence is not permission to execute.
5. Never mark a skipped or unavailable case as passed.

Do not commit a record containing credentials, private grid URLs, resident
identifiers, or other environment secrets. Redact those values while retaining
the exact runtime/compiler build identifiers needed to reproduce the result.
