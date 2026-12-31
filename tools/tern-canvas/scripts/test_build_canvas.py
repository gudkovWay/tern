import json
import tempfile
import unittest
from pathlib import Path

from build_canvas import CanvasValidationError, _edge_path, _highlight_lines, _markdown_blocks, _segment_clear, _wrap_highlight_lines, compile_canvas, validate_ir


class BuildCanvasTests(unittest.TestCase):
    def minimal_ir(self):
        return {
            "schema": "tern.canvas.ir",
            "version": 1,
            "canvas": {"id": "demo", "title": "Demo"},
            "nodes": [
                {"id": "source", "type": "card", "label": "Source", "group": "inputs"},
                {"id": "target", "type": "card", "label": "Target", "group": "outputs"},
            ],
            "edges": [{"id": "source-target", "source": "source", "target": "target", "label": "reads"}],
        }

    def test_project_views_keep_manual_positions_and_notes(self):
        ir = self.minimal_ir()
        ir["canvas"].update(project="app", view="specification")
        ir["nodes"][0].update(status="proposed", decisions=["Prefer local state"])
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "spec.terncanvas"
            saved = compile_canvas(ir, out)["document"]
            self.assertEqual("dots", saved["paper"])
            source = next(e for e in saved["edits"] if e.get("ref") == "node:source")
            self.assertEqual(20, source["font_size"])
            source["x"] = 176
            saved["edits"].append({"op": "add", "type": "note", "ref": "manual", "text": "Keep me"})
            out.write_text(json.dumps(saved))
            ir["nodes"].insert(0, {"id": "extra", "type": "card", "label": "Extra", "group": "inputs"})
            ir["nodes"][1]["decisions"].append("Reconsider after release")
            result = compile_canvas(ir, out)["document"]
            refs = {e.get("ref"): e for e in result["edits"]}
            self.assertEqual(176, refs["node:source"]["x"])
            self.assertGreater(refs["node:extra"]["y"], refs["node:source"]["y"])
            self.assertEqual("Keep me", refs["manual"]["text"])
            self.assertEqual(2, len(refs["node:source"]["insight"]["decisions"]))
            ir["canvas"]["project"] = "other"
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, out)

    def test_changes_compare_stable_ids_and_source_bytes(self):
        ir = self.minimal_ir()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ir["canvas"].update(project="app", view="specification")
            ir["nodes"][1]["status"] = "planned"
            spec = compile_canvas(ir, root / "spec.terncanvas")["document"]
            ir["canvas"]["view"] = "changes"
            ir["sourceRoot"] = tmp
            ir["nodes"][0]["anchor"] = {"path": "main.py", "line": 1}
            ir["nodes"][1]["id"] = ir["edges"][0]["target"] = "other"
            ir["nodes"][1]["status"] = "new"
            (root / "main.py").write_text("print(1)\n")
            out = root / "changes.terncanvas"
            doc = compile_canvas(ir, out, specification=spec)["document"]
            self.assertEqual(["target"], doc["comparison"]["missing"])
            self.assertEqual(["other"], doc["comparison"]["extra"])
            anchor = next(e for e in doc["edits"] if e.get("ref") == "node:source")["insight"]["anchor"]
            self.assertEqual(64, len(anchor["sha256"]))
            ir["nodes"][0]["anchor"]["path"] = "../outside"
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, out, specification=spec)

    def test_architecture_layers_and_invalid_profile(self):
        ir = self.minimal_ir()
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "architecture.terncanvas"
            ir["canvas"].update(project="app", view="architecture")
            doc = compile_canvas(ir, out)["document"]
            cards = [e for e in doc["edits"] if e.get("ref", "").startswith("node:")]
            self.assertLess(cards[0]["y"], cards[1]["y"])
            ir["canvas"]["view"] = "unknown"
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, out)

    def test_view_code_output_and_source_are_scoped(self):
        ir = self.minimal_ir()
        ir["canvas"].update(project="app", view="changes")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ir["sourceRoot"] = tmp
            code = {"sourcePath": "../other.py"}
            ir["nodes"][0]["code"] = code
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, root / "map.terncanvas")
            code.update(text="hello", id="../other")
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, root / "map.terncanvas")

    def test_explicit_locale_and_profile_override(self):
        ir = self.minimal_ir()
        ir["canvas"].update(project="app", view="specification", locale="en", title_ru="Демо")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cfg = root / "style.json"
            cfg.write_text(json.dumps({"profiles": {"specification": {"paper": "grid"}}}))
            doc = compile_canvas(ir, root / "map.terncanvas", cfg)["document"]
            self.assertEqual(("Demo", "grid"), (doc["title"], doc["paper"]))

    def test_validates_referential_integrity(self):
        ir = self.minimal_ir()
        validate_ir(ir)
        ir["edges"][0]["target"] = "missing"
        with self.assertRaises(CanvasValidationError):
            validate_ir(ir)

    def test_compile_is_deterministic_and_writes_native_canvas(self):
        ir = self.minimal_ir()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            first = compile_canvas(ir, root / "demo.terncanvas")
            second = compile_canvas(ir, root / "demo-again.terncanvas")
            first_text = (root / "demo.terncanvas").read_text(encoding="utf-8")
            second_text = (root / "demo-again.terncanvas").read_text(encoding="utf-8")
            self.assertEqual(first_text, second_text)
            document = json.loads(first_text)
            self.assertEqual(document["version"], 1)
            self.assertTrue(any(edit["type"] == "arrow" for edit in document["edits"]))
            self.assertTrue(any(edit["op"] == "show" for edit in document["edits"]))
            self.assertGreater(first["bounds"]["w"], 0)

    def test_code_card_uses_configured_weight_and_writes_assets(self):
        ir = self.minimal_ir()
        ir["nodes"][0]["code"] = {
            "id": "example",
            "text": "def load(value):\n    return value + 1\n",
            "language": "python",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = root / "style.json"
            config.write_text(
                json.dumps({"typography": {"code": {"bold": True, "italic": True}}}),
                encoding="utf-8",
            )
            result = compile_canvas(ir, root / "demo.terncanvas", config)
            svg = (root / "code-cards" / "example.svg").read_text(encoding="utf-8")
            self.assertTrue((root / "code-cards" / "example.png").is_file())
            self.assertIn('font-weight="bold"', svg)
            self.assertIn('font-style="italic"', svg)
            self.assertLess(result["manifest"]["codeCards"][0]["width"], 3000)
    def test_highlight_lines_preserve_source_newlines(self):
        lines = _highlight_lines(
            "class A:\n    def run(self):\n        return 1\n",
            "python",
            {"ink": "#e6edf3"},
        )
        self.assertEqual(3, len(lines))
        self.assertEqual("class A:", "".join(part for _color, part in lines[0]))
        self.assertIn("def run", "".join(part for _color, part in lines[1]))
        self.assertIn("return 1", "".join(part for _color, part in lines[2]))
    def test_wrapped_code_preserves_source_line_numbers(self):
        lines = _highlight_lines(
            'title = code.get("language") or "text"\nnext_value = 1\n',
            "python",
            {"ink": "#e6edf3"},
        )
        wrapped = _wrap_highlight_lines(lines, 20)
        numbers = [source_line for _line, source_line in wrapped if source_line is not None]
        self.assertEqual([1, 2], numbers)
        self.assertIn(None, [source_line for _line, source_line in wrapped])
        first_line = "".join(part for line, _source_line in wrapped[:2] for _color, part in line)
        self.assertIn("language", first_line)

    def test_markdown_blocks_and_card_use_document_headings(self):
        markdown = "---\nname: demo\n---\n# Term canvas\n\n## Current state\n\nA short **paragraph**.\n"
        blocks = _markdown_blocks(markdown)
        self.assertEqual(["frontmatter", "heading", "heading", "paragraph"], [block["kind"] for block in blocks])
        ir = self.minimal_ir()
        ir["nodes"][0]["code"] = {"id": "guide", "text": markdown, "language": "markdown", "title": "GUIDE.md"}
        with tempfile.TemporaryDirectory() as tmp:
            result = compile_canvas(ir, Path(tmp) / "demo.terncanvas")
            svg = (Path(tmp) / "code-cards" / "guide.svg").read_text(encoding="utf-8")
        self.assertEqual("markdown", result["manifest"]["codeCards"][0]["renderMode"])
        self.assertNotIn("# Term canvas", svg)
        self.assertNotIn("## Current state", svg)
        self.assertIn("Term canvas", svg)
        self.assertIn("Current state", svg)
    def test_russian_locale_uses_display_overrides_and_preserves_evidence(self):
        ir = self.minimal_ir()
        ir["canvas"].update({"title_ru": "Демо", "subtitle_ru": "Описание"})
        ir["nodes"][0].update({
            "label_ru": "Источник",
            "kind": "source",
            "kind_ru": "источник",
            "group_ru": "Входы",
            "status": "new",
            "status_ru": "новый",
            "summary_ru": "Русское описание.",
            "source": "src/example.py:1-2",
        })
        ir["edges"][0]["label_ru"] = "читает"
        ir["provenance"] = {"summary": "Evidence", "summary_ru": "Доказательства"}
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "style.json"
            config.write_text(json.dumps({"locale": "ru"}), encoding="utf-8")
            document = compile_canvas(ir, Path(tmp) / "demo.terncanvas", config)["document"]
        text_edits = [str(edit.get("text", "")) for edit in document["edits"] if edit.get("text") is not None]
        self.assertEqual("ru", document["locale"])
        self.assertIn("Демо", text_edits)
        self.assertIn("Описание", text_edits)
        self.assertTrue(any("Источник" in text for text in text_edits))
        self.assertTrue(any("статус: новый" in text for text in text_edits))
        self.assertTrue(any("src/example.py:1-2" in text for text in text_edits))
        self.assertIn("читает", text_edits)



    def test_routes_edge_around_code_obstacle(self):
        source = {"x": 0.0, "y": 0.0, "w": 100.0, "h": 100.0}
        target = {"x": 0.0, "y": 600.0, "w": 100.0, "h": 100.0}
        obstacle = [(-20.0, 140.0, 300.0, 410.0)]
        path = _edge_path(source, target, obstacle)
        self.assertGreater(len(path), 2)
        self.assertTrue(all(_segment_clear(start, end, obstacle) for start, end in zip(path, path[1:])))
    def test_compiler_emits_point_routed_segments_around_code_card(self):
        ir = self.minimal_ir()
        ir["nodes"][0]["geometry"] = {"x": 0, "y": 0, "width": 420, "height": 190}
        ir["nodes"][0]["code"] = {
            "id": "example",
            "text": "def load(value):\n    return value + 1\n",
            "language": "python",
        }
        ir["nodes"][1]["geometry"] = {"x": 0, "y": 1500, "width": 420, "height": 190}
        with tempfile.TemporaryDirectory() as tmp:
            document = compile_canvas(ir, Path(tmp) / "demo.terncanvas")["document"]
        edge_edits = [edit for edit in document["edits"] if edit.get("ref", "").startswith("edge:")]
        self.assertTrue(any(edit["type"] == "line" for edit in edge_edits))
        self.assertTrue(any(edit["type"] == "arrow" for edit in edge_edits))
        self.assertTrue(all("from_point" in edit and "to_point" in edit for edit in edge_edits))
        self.assertTrue(all("from_shape" not in edit and "to_shape" not in edit for edit in edge_edits))
        self.assertEqual(len(edge_edits), len({edit["ref"] for edit in edge_edits}))


    def test_rejects_invalid_palette_token(self):
        ir = self.minimal_ir()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = root / "style.json"
            config.write_text(json.dumps({"palette": {"config": "purple"}}), encoding="utf-8")
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, root / "demo.terncanvas", config)
    def test_rejects_image_escape(self):
        ir = self.minimal_ir()
        ir["nodes"][0]["image"] = {"path": "../outside.png"}
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(CanvasValidationError):
                compile_canvas(ir, Path(tmp) / "demo.terncanvas")


if __name__ == "__main__":
    unittest.main()
