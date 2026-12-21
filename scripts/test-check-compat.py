#!/usr/bin/env python3
import copy
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("compat", Path(__file__).with_name("check-compat.py"))
compat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compat)


class CompatibilityTest(unittest.TestCase):
    def test_optional_additions_pass_but_removals_constraints_and_required_additions_fail(self):
        old = {"paths": {"/v1": {"get": {"parameters": [{"name": "n", "in": "query", "schema": {"type": "integer"}}]}}},
               "components": {"schemas": {"Reply": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}}}}
        new = copy.deepcopy(old)
        new["components"]["schemas"]["Reply"]["properties"]["optional"] = {"type": "string"}
        new["paths"]["/new"] = {"get": {}}
        compat.contract(old, new)
        for mutate in (
            lambda d: d["paths"].pop("/v1"),
            lambda d: d["components"]["schemas"]["Reply"]["required"].append("optional"),
            lambda d: d["paths"]["/v1"]["get"]["parameters"][0]["schema"].update(minimum=1),
            lambda d: d["paths"]["/v1"]["get"]["parameters"].append({"name": "token", "in": "query", "required": True}),
        ):
            bad = copy.deepcopy(new)
            mutate(bad)
            with self.assertRaises(ValueError):
                compat.contract(old, bad)

    def test_only_additive_sql_passes(self):
        for sql in ("CREATE TABLE fresh (id INTEGER);", "ALTER TABLE jobs ADD COLUMN note TEXT;",
                    "ALTER TABLE jobs ADD COLUMN count INTEGER NOT NULL DEFAULT 0;"):
            compat.additive_sql(sql)
        for sql in ("DROP TABLE jobs;", "DELETE FROM jobs;", "ALTER TABLE jobs RENAME TO old;",
                    "ALTER TABLE jobs ADD COLUMN n INTEGER NOT NULL;", "CREATE UNIQUE INDEX x ON jobs(id);",
                    "ALTER TABLE jobs ADD COLUMN n INTEGER NOT NULL DEFAULT NULL;"):
            with self.assertRaises(ValueError, msg=sql):
                compat.additive_sql(sql)

    def test_relay_route_and_wire_types(self):
        old = '.route("/events", get(events))\npub struct Reply { pub id: i64, }'
        compat.relay_contract(old, old + '\n.route("/new", get(new))')
        for new in (old.replace('get(events)', 'post(events)'), old.replace('id: i64', 'id: String')):
            with self.assertRaises(ValueError):
                compat.relay_contract(old, new)


if __name__ == "__main__":
    unittest.main()
