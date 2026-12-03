"""Check the public and effective JSON Schema against the default DTMF profile."""

import json
import unittest
from decimal import Decimal
from pathlib import Path

from jsonschema import Draft202012Validator

ROOT = Path(__file__).resolve().parents[1]


class DtmfBindingSchemaTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        schema = json.loads(
            (ROOT / "repeater-management.schema.json").read_text(),
            parse_float=Decimal,
        )
        cls.definitions = schema["$defs"]
        cls.sparse = cls.validator("dtmfMapping")
        cls.effective = cls.validator("effectiveDtmfMapping")

    @classmethod
    def validator(cls, definition):
        return Draft202012Validator(
            {"$ref": f"#/$defs/{definition}", "$defs": cls.definitions}
        )

    def test_default_bindings_remain_editable_and_disableable(self):
        defaults = json.loads(
            (ROOT / "rust/core/src/command_language/defaults.json").read_text(),
            parse_float=Decimal,
        )
        for key, mapping in defaults.items():
            with self.subTest(binding=key):
                self.effective.validate(dict(mapping, binding_enabled=True))
                edited = dict(mapping, binding_enabled=False, binding_name="Label")
                self.sparse.validate(edited)
                self.effective.validate(edited)

    def test_binding_name_is_optional_and_real_action_names_are_separate(self):
        self.sparse.validate({"binding_name": "📻" * 63})
        self.assertFalse(self.sparse.is_valid({"binding_name": "📻" * 64}))
        self.assertFalse(self.sparse.is_valid({"binding_name": 7}))
        self.effective.validate(
            {
                "binding_name": "Switch fan on",
                "action": "set_output",
                "name": "fan",
                "state": "on",
                "command": "A",
                "protected": False,
                "binding_enabled": True,
            }
        )
        alias = json.loads((ROOT / "docs/controller-command-actions.json").read_text())
        self.effective.validate(alias["dtmf_mapping_contract"]["macro_alias"])

    def test_timed_telemetry_action_requires_exact_target_and_state(self):
        cases = (("identifier", True), ("announcement", False), ("tail", True))
        macro = self.validator("commandMacroAction")
        for kind, enabled in cases:
            with self.subTest(kind=kind):
                action = {
                    "action": "set_telemetry_enabled",
                    "kind": kind,
                    "name": "net-message",
                    "enabled": enabled,
                }
                macro.validate(action)
                binding = dict(
                    action, command="A", protected=False, binding_enabled=True
                )
                self.effective.validate(binding)
                del binding["enabled"]
                self.sparse.validate(binding)
                self.assertFalse(self.effective.is_valid(binding))
                self.assertFalse(macro.is_valid(dict(action, kind="courtesy")))
                self.assertFalse(macro.is_valid(dict(action, name="display name")))

    def test_radio_fallback_has_an_explicit_closed_choice(self):
        shapes = self.definitions["dtmfActionBindingShapes"]["anyOf"]
        (radio,) = (s for s in shapes if s.get("title") == "Remote radio command")
        self.assertEqual(radio["properties"]["action"], {"const": "radio"})
        self.assertFalse(radio["additionalProperties"])
        self.assertNotIn("operation", radio["properties"])


if __name__ == "__main__":
    unittest.main()
