"""Tests of the settings window's logic; needs GTK 4 and libadwaita, but no display."""

import json
import tomllib
import unittest
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).parents[1] / "resources" / "rustwm-settings"
loader = SourceFileLoader("rustwm_settings", str(SCRIPT))
app = module_from_spec(spec_from_loader(loader.name, loader))
loader.exec_module(app)


class SettingsTest(unittest.TestCase):
    def test_values_are_toml(self):
        for value in [True, 25, -0.35, 2.0, "", 'a "b" \\ æ', "tab\t"]:
            text = f"x = {app.toml_literal(value)}"
            self.assertEqual(tomllib.loads(text)["x"], value, text)

    def test_lookup_follows_a_dotted_key(self):
        settings = json.loads('{"output": {"scale": null, "monitor": {"DP-1": {"scale": 1.5}}}}')
        self.assertIsNone(app.lookup(settings, "output.scale"))
        self.assertEqual(app.lookup(settings, "output.monitor.DP-1.scale"), 1.5)

    def test_scale_is_that_of_the_windows_monitor(self):
        in_file = ["output.monitor.DP-1.scale", "output.scale"]
        self.assertEqual(app.scale_key(in_file, "DP-1", False), "output.monitor.DP-1.scale")
        self.assertEqual(app.scale_key(in_file, "eDP-1", False), "output.scale")
        self.assertEqual(app.scale_key(in_file, "eDP-1", True), "output.monitor.eDP-1.scale")
        self.assertEqual(app.scale_key([], None, True), "output.scale")

    def test_errors_are_summed_up_on_one_line(self):
        self.assertEqual(app.summary("config.toml is read-only"), "config.toml is read-only")
        error = "TOML parse error at line 2, column 8\n  |\n2 | mode = 1\n  |  ^\nwrong type\n"
        self.assertEqual(app.summary(error), "TOML parse error at line 2, column 8: wrong type")
        self.assertEqual(app.summary(""), "unknown error")

    def test_the_two_indicators_have_a_switch_each(self):
        # Real rows need a display.
        rows = {name: mock.DEFAULT for name in ["AutomaticScale", "Scale", "Switch", "Number", "Slider", "Choice", "Text"]}
        with mock.patch.multiple(app, **rows) as made:
            app.pages()
        titles = {call.args[0]: call.args[1] for call in made["Switch"].call_args_list}
        self.assertEqual(titles["osd.enabled"], "Brightness and volume level")
        self.assertEqual(titles["osd.desktops"], "Desktop indicator")


if __name__ == "__main__":
    unittest.main()
