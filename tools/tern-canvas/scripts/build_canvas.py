#!/usr/bin/env python3
"""Compile a small canonical graph IR into a persisted Tern .terncanvas file."""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import math
import os
import re
import subprocess
import sys
import tempfile
import textwrap
from pathlib import Path
from typing import Any
try:
    from pygments import lex
    from pygments.lexers import TextLexer, get_lexer_by_name
    from pygments.token import Comment, Keyword, Name, Number, Operator, String, Token
except ImportError:  # pragma: no cover - the host image has Pygments installed
    lex = None
    TextLexer = None
    get_lexer_by_name = None
    Comment = Keyword = Name = Number = Operator = String = Token = None


class CanvasValidationError(ValueError):
    pass


DEFAULT_CONFIG: dict[str, Any] = {
    "locale": "ru",
    "look": "clean",
    "paper": "none",
    "palette": {
        "ink": "ink",
        "muted": "light slate",
        "accent": "blue",
        "new": "green",
        "changed": "orange",
        "removed": "red",
        "config": "violet",
        "card_fill": "none",
        "code_fill": "#0d1117",
        "code_stroke": "#30363d",
    },
    "typography": {
        "title": {"font_size": 34, "bold": True, "italic": False},
        "subtitle": {"font_size": 18, "bold": False, "italic": False},
        "section": {"font_size": 22, "bold": True, "italic": False},
        "node": {"font_size": 18, "bold": False, "italic": False},
        "note": {"font_size": 15, "bold": False, "italic": False},
        "code": {
            "font_family": "MonaspiceKr Nerd Font Mono",
            "font_size": 18,
            "bold": False,
            "italic": False,
            "line_numbers": True,
        },
        "markdown": {
            "font_family": "MonaspiceKr Nerd Font Mono",
            "font_size": 17,
            "line_height": 1.45,
            "h1_size": 32,
            "h2_size": 24,
            "h3_size": 20,
            "meta_size": 13,
            "padding": 36,
            "heading_gap": 18,
            "block_gap": 14,
        },
    },
    "layout": {
        "padding": 80,
        "header_height": 260,
        "subtitle_offset": 56,
        "section_gap": 24,
        "section_label_gap": 42,
        "node_width": 420,
        "node_height": 190,
        "column_gap": 140,
        "row_gap": 90,
        "max_columns": 4,
        "code_width": 1120,
        "code_gap": 35,
        "code_height": 1150,
        "edge_route": "elbow",
    },
}

ALLOWED_LOOKS = {"clean", "mono", "sketch"}
ALLOWED_PAPERS = {"none", "dots", "grid", "lines"}
ALLOWED_LOCALES = {"en", "ru"}
ALLOWED_DIRECTIONS = {"LR", "TB"}
STATUS_COLORS = {
    "existing": "muted",
    "context": "muted",
    "new": "green",
    "changed": "orange",
    "removed": "red",
    "planned": "blue",
    "config": "violet",
}
PALETTE_COLORS = {
    "ink", "red", "orange", "yellow", "green", "emerald", "cyan", "sky",
    "blue", "violet", "pink", "indigo", "slate", "light slate", "pale slate",
    "paper", "none",
}

def _valid_palette_color(value: Any) -> bool:
    if value in PALETTE_COLORS:
        return True
    if not isinstance(value, str) or not value.startswith("#") or len(value) not in (4, 7, 9):
        return False
    return all(char in "0123456789abcdefABCDEF" for char in value[1:])
def _normalize_locale(value: Any) -> str:
    if not isinstance(value, str):
        raise CanvasValidationError(f"unsupported locale: {value}")
    locale = value.lower().split("-", 1)[0]
    if locale not in ALLOWED_LOCALES:
        raise CanvasValidationError(f"unsupported locale: {value}")
    return locale



def _deep_merge(base: dict[str, Any], override: dict[str, Any]) -> dict[str, Any]:
    merged = dict(base)
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = _deep_merge(merged[key], value)
        else:
            merged[key] = value
    return merged


VIEW_DEFAULTS = {
    "architecture": {"layout": {"node_width": 420, "node_height": 190, "direction": "TB"},
                     "typography": {"node": {"font_size": 18}}, "paper": "none"},
    "specification": {"layout": {"node_width": 500, "node_height": 240, "column_gap": 180, "row_gap": 120},
                      "typography": {"node": {"font_size": 20}}, "paper": "dots",
                      "palette": {"planned": "#aacbe0", "proposed": "#d7bee2", "question": "#fdffb6",
                                  "blocked": "#ffb4ab", "verified": "#caffbf"}},
    "changes": {"layout": {"node_width": 380, "node_height": 170, "column_gap": 110, "row_gap": 74},
                "typography": {"node": {"font_size": 16}}, "paper": "none"},
}

def load_config(path: Path | None = None, view: str | None = None) -> dict[str, Any]:
    path = path or Path.home() / ".config" / "tern" / "tern-omp-canvas.json"
    try:
        raw = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
    except (OSError, json.JSONDecodeError) as exc:
        raise CanvasValidationError(f"cannot read canvas config {path}: {exc}") from exc
    if not isinstance(raw, dict):
        raise CanvasValidationError("canvas config must be an object")
    config = _deep_merge(DEFAULT_CONFIG, raw)
    if view is not None:
        if not isinstance(view, str) or view not in VIEW_DEFAULTS:
            raise CanvasValidationError(f"unknown canvas view: {view}")
        profiles = raw.get("profiles", {})
        if not isinstance(profiles, dict) or not isinstance(profiles.get(view, {}), dict):
            raise CanvasValidationError("profiles must map views to config objects")
        config = _deep_merge(_deep_merge(config, VIEW_DEFAULTS[view]), profiles.get(view, {}))
    config["locale"] = _normalize_locale(config.get("locale", "ru"))
    if config["look"] not in ALLOWED_LOOKS:
        raise CanvasValidationError(f"unsupported look: {config['look']}")
    if config["paper"] not in ALLOWED_PAPERS:
        raise CanvasValidationError(f"unsupported paper: {config['paper']}")
    for role in ("ink", "muted", "accent", "new", "changed", "removed", "config", "card_fill"):
        if not _valid_palette_color(config["palette"].get(role)):
            raise CanvasValidationError(f"unsupported palette color for {role}: {config['palette'].get(role)}")
    return config


def _text(value: Any, field: str, limit: int = 4000) -> str:
    if not isinstance(value, str) or not value.strip():
        raise CanvasValidationError(f"{field} must be non-empty text")
    if len(value) > limit:
        raise CanvasValidationError(f"{field} exceeds {limit} characters")
    if any(ord(char) < 32 and char not in "\n\t\r" for char in value):
        raise CanvasValidationError(f"{field} contains control characters")
    return value


def _finite_number(value: Any, field: str, minimum: float | None = None) -> float:
    if not isinstance(value, (int, float)) or not math.isfinite(value):
        raise CanvasValidationError(f"{field} must be finite")
    number = float(value)
    if minimum is not None and number < minimum:
        raise CanvasValidationError(f"{field} must be >= {minimum}")
    return number


def _safe_relative_path(value: Any, field: str) -> str:
    path = _text(value, field, 1000)
    candidate = Path(path)
    if candidate.is_absolute() or ".." in candidate.parts:
        raise CanvasValidationError(f"{field} must stay inside the project and cannot contain '..'")
    return path.replace(os.sep, "/")


def validate_ir(ir: Any) -> dict[str, Any]:
    if not isinstance(ir, dict):
        raise CanvasValidationError("IR must be an object")
    if ir.get("schema") != "tern.canvas.ir" or ir.get("version") != 1:
        raise CanvasValidationError("IR must use schema tern.canvas.ir version 1")
    canvas = ir.get("canvas")
    if not isinstance(canvas, dict):
        raise CanvasValidationError("canvas must be an object")
    _text(canvas.get("title"), "canvas.title", 80)
    if canvas.get("locale") is not None:
        _normalize_locale(canvas["locale"])
    for field, limit in (("title_ru", 80), ("subtitle_ru", 500)):
        if canvas.get(field) is not None:
            _text(canvas[field], f"canvas.{field}", limit)
    nodes = ir.get("nodes")
    edges = ir.get("edges", [])
    if not isinstance(nodes, list) or not nodes:
        raise CanvasValidationError("nodes must be a non-empty array")
    if len(nodes) > 500:
        raise CanvasValidationError("nodes exceeds 500")
    if not isinstance(edges, list) or len(edges) > 1500:
        raise CanvasValidationError("edges must be an array with at most 1500 items")

    node_ids: set[str] = set()
    for index, node in enumerate(nodes):
        if not isinstance(node, dict):
            raise CanvasValidationError(f"nodes[{index}] must be an object")
        node_id = _text(node.get("id"), f"nodes[{index}].id", 200)
        if node_id in node_ids:
            raise CanvasValidationError(f"duplicate node id: {node_id}")
        node_ids.add(node_id)
        _text(node.get("label") or node.get("text"), f"nodes[{index}].label", 1200)
        for field, limit in (("label_ru", 1200), ("kind_ru", 40), ("group_ru", 200), ("status_ru", 30), ("summary_ru", 3000)):
            if node.get(field) is not None:
                _text(node[field], f"nodes[{index}].{field}", limit)
        if node.get("group") is not None:
            _text(node["group"], f"nodes[{index}].group", 200)
        if node.get("summary") is not None:
            _text(node["summary"], f"nodes[{index}].summary", 3000)
        if node.get("status") is not None:
            _text(node["status"], f"nodes[{index}].status", 30)
        geometry = node.get("geometry")
        if geometry is not None:
            if not isinstance(geometry, dict):
                raise CanvasValidationError(f"nodes[{index}].geometry must be an object")
            for key in ("x", "y", "width", "height"):
                _finite_number(geometry.get(key), f"nodes[{index}].geometry.{key}", 0 if key in ("width", "height") else None)
        image = node.get("image")
        if image is not None:
            if not isinstance(image, dict):
                raise CanvasValidationError(f"nodes[{index}].image must be an object")
            _safe_relative_path(image.get("path"), f"nodes[{index}].image.path")
        code = node.get("code")
        if code is not None and not isinstance(code, dict):
            raise CanvasValidationError(f"nodes[{index}].code must be an object")

    edge_ids: set[str] = set()
    for index, edge in enumerate(edges):
        if not isinstance(edge, dict):
            raise CanvasValidationError(f"edges[{index}] must be an object")
        edge_id = _text(edge.get("id"), f"edges[{index}].id", 200)
        if edge_id in edge_ids:
            raise CanvasValidationError(f"duplicate edge id: {edge_id}")
        edge_ids.add(edge_id)
        for endpoint in ("source", "target"):
            value = _text(edge.get(endpoint), f"edges[{index}].{endpoint}", 200)
            if value not in node_ids:
                raise CanvasValidationError(f"edges[{index}].{endpoint} references missing node {value}")
        if edge.get("label") is not None:
            _text(edge["label"], f"edges[{index}].label", 400)
        if edge.get("label_ru") is not None:
            _text(edge["label_ru"], f"edges[{index}].label_ru", 400)
    return ir


def _truncate(value: str, limit: int) -> str:
    value = str(value)
    return value if len(value) <= limit else value[: max(0, limit - 1)] + "…"


def _node_status(node: dict[str, Any]) -> str:
    return str(node.get("status") or "existing")
RU_STATUS_LABELS = {
    "existing": "существует",
    "context": "контекст",
    "new": "новый",
    "changed": "изменён",
    "removed": "удалён",
    "planned": "запланирован",
    "proposed": "предложение",
    "question": "открытый вопрос",
    "blocked": "блокер",
    "verified": "проверено",
    "config": "конфигурация",
}
RU_KIND_LABELS = {
    "config": "конфигурация",
    "policy": "политика",
    "runtime": "среда выполнения",
    "presentation": "представление",
    "plugin": "плагин",
    "storage": "хранилище",
    "knowledge": "знания",
    "schema": "схема",
    "asset": "ресурс",
    "adapter": "адаптер",
    "artifact": "артефакт",
    "component": "компонент",
    "renderer": "рендерер",
    "worker": "воркер",
    "delivery": "доставка",
    "guard": "гейт",
    "boundary": "граница",
    "verification": "проверка",
    "source": "источник",
    "pipeline": "конвейер",
    "service": "сервис",
}
RU_GROUP_LABELS = {
    "Tern host": "Хост Tern",
    "Output": "Результат",
    "Semantic input": "Семантический ввод",
    "Presentation": "Представление",
    "Verification": "Проверка",
    "Entry": "Вход",
    "Gates": "Гейты",
    "Delivery": "Доставка",
    "Host": "Хост",
    "Inputs": "Входы",
    "Assessment": "Оценка",
}


def _effective_locale(ir: dict[str, Any], config: dict[str, Any]) -> str:
    canvas = ir.get("canvas") if isinstance(ir.get("canvas"), dict) else {}
    return _normalize_locale(canvas.get("locale") or config.get("locale", "ru"))


def _localized_value(value: dict[str, Any], key: str, locale: str) -> str:
    if locale == "ru":
        localized = value.get(f"{key}_ru")
        if isinstance(localized, str) and localized.strip():
            return localized
    raw = value.get(key)
    return str(raw) if raw is not None else ""


def _display_kind(node: dict[str, Any], locale: str) -> str:
    raw = _localized_value(node, "kind", locale)
    if locale == "ru" and "kind_ru" not in node:
        return RU_KIND_LABELS.get(raw, raw)
    return raw


def _display_group(node: dict[str, Any], locale: str) -> str:
    raw = _localized_value(node, "group", locale)
    if locale == "ru" and "group_ru" not in node:
        return RU_GROUP_LABELS.get(raw, raw)
    return raw


def _display_status(node: dict[str, Any], locale: str) -> str:
    raw = _node_status(node)
    if locale == "ru":
        return _localized_value(node, "status", locale) if "status_ru" in node else RU_STATUS_LABELS.get(raw, raw)
    return raw


def _typography(config: dict[str, Any], role: str) -> dict[str, Any]:
    value = config["typography"].get(role, config["typography"]["node"])
    return {
        "font_size": int(value.get("font_size", 18)),
        "bold": bool(value.get("bold", False)),
        "italic": bool(value.get("italic", False)),
    }


def _header_metrics(config: dict[str, Any]) -> dict[str, float]:
    layout = config["layout"]
    padding = float(layout["padding"])
    title_size = float(_typography(config, "title")["font_size"])
    subtitle_size = float(_typography(config, "subtitle")["font_size"])
    subtitle_offset = max(float(layout.get("subtitle_offset", 56)), title_size * 1.35 + 20)
    subtitle_height = subtitle_size * 1.35
    section_gap = float(layout.get("section_gap", 24))
    section_label_gap = float(layout.get("section_label_gap", 42))
    minimum_header = padding + subtitle_offset + subtitle_height + section_gap + section_label_gap
    return {
        "subtitle_offset": subtitle_offset,
        "section_label_gap": section_label_gap,
        "header_height": max(float(layout["header_height"]), minimum_header),
    }


def _svg_color(token: Any, fallback: str) -> str:
    if not isinstance(token, str) or not token:
        return fallback
    if token.startswith("#") and len(token) in (4, 7, 9):
        return token
    return fallback


def _token_color(token_type: Any, palette: dict[str, str]) -> str:
    if token_type in (Comment, Comment.Multiline, Comment.Single):
        return "#8b949e"
    if token_type in Keyword:
        return "#ff7b72"
    if token_type in Name.Function:
        return "#d2a8ff"
    if token_type in Name.Class:
        return "#ffa657"
    if token_type in Name:
        return "#79c0ff"
    if token_type in String:
        return "#a5d6ff"
    if token_type in Number:
        return "#79c0ff"
    if token_type in Operator:
        return "#ff7b72"
    return palette.get("ink", "#e6edf3") if isinstance(palette.get("ink"), str) and palette["ink"].startswith("#") else "#e6edf3"


def _highlight_lines(text: str, language: str, palette: dict[str, str]) -> list[list[tuple[str, str]]]:
    if lex is None or get_lexer_by_name is None:
        return [[("#e6edf3", line)] for line in text.splitlines() or [""]]
    try:
        lexer = get_lexer_by_name(language or "text")
    except Exception:
        lexer = TextLexer()
    lines: list[list[tuple[str, str]]] = [[]]
    for token_type, value in lex(text, lexer):
        color = _token_color(token_type, palette)
        chunks = value.splitlines(keepends=True) or [""]
        for chunk in chunks:
            content = chunk.rstrip("\r\n")
            if content:
                lines[-1].append((color, content))
            if chunk.endswith(("\n", "\r")):
                lines.append([])
    if len(lines) > 1 and not lines[-1] and text.endswith(("\n", "\r")):
        lines.pop()
    return lines or [[]]

def _merge_colored_chars(chars: list[tuple[str, str]]) -> list[tuple[str, str]]:
    merged: list[tuple[str, str]] = []
    for color, char in chars:
        if merged and merged[-1][0] == color:
            merged[-1] = (color, merged[-1][1] + char)
        else:
            merged.append((color, char))
    return merged


def _wrap_highlight_line(line: list[tuple[str, str]], max_chars: int) -> list[list[tuple[str, str]]]:
    if not line:
        return [[]]
    chars = [(color, char) for color, value in line for char in value]
    chunks: list[list[tuple[str, str]]] = []
    start = 0
    while start < len(chars):
        hard_end = min(start + max_chars, len(chars))
        end = hard_end
        if hard_end < len(chars):
            for index in range(hard_end - 1, start, -1):
                if chars[index][1].isspace() and index > start + max_chars // 2:
                    end = index + 1
                    break
        chunks.append(_merge_colored_chars(chars[start:end]))
        start = end
    return chunks or [[]]


def _wrap_highlight_lines(lines: list[list[tuple[str, str]]], max_chars: int = 100) -> list[tuple[list[tuple[str, str]], int | None]]:
    wrapped: list[tuple[list[tuple[str, str]], int | None]] = []
    for source_line, line in enumerate(lines, 1):
        chunks = _wrap_highlight_line(line, max_chars)
        for chunk_index, chunk in enumerate(chunks):
            wrapped.append((chunk, source_line if chunk_index == 0 else None))
    return wrapped or [([], 1)]



MARKDOWN_LANGUAGES = {"markdown", "md", "mdown", "mkdn"}


def _markdown_table_row(line: str) -> list[str]:
    value = line.strip()
    if value.startswith("|"):
        value = value[1:]
    if value.endswith("|"):
        value = value[:-1]
    return [cell.strip() for cell in value.split("|")]


def _markdown_is_table_separator(line: str) -> bool:
    cells = _markdown_table_row(line)
    return bool(cells) and all(re.fullmatch(r":?-+:?", cell.replace(" ", "")) for cell in cells)


def _markdown_blocks(text: str) -> list[dict[str, Any]]:
    lines = text.replace("\r\n", "\n").replace("\r", "\n").splitlines()
    blocks: list[dict[str, Any]] = []
    index = 0
    if lines and lines[0].strip() == "---":
        end = next((pos for pos in range(1, len(lines)) if lines[pos].strip() == "---"), None)
        if end is not None:
            rows: list[tuple[str, str]] = []
            for line in lines[1:end]:
                match = re.match(r"^\s*([^:#]+):\s*(.*)$", line)
                if match:
                    rows.append((match.group(1).strip(), match.group(2).strip()))
            if rows:
                blocks.append({"kind": "frontmatter", "rows": rows})
            index = end + 1
    while index < len(lines):
        line = lines[index]
        stripped = line.strip()
        if not stripped:
            index += 1
            continue
        fence = re.match(r"^\s*(```+|~~~+)\s*([\w.+-]*)\s*$", line)
        if fence:
            marker = fence.group(1)[0]
            language = fence.group(2) or "text"
            index += 1
            code_lines: list[str] = []
            while index < len(lines) and not lines[index].lstrip().startswith(marker * 3):
                code_lines.append(lines[index])
                index += 1
            if index < len(lines):
                index += 1
            blocks.append({"kind": "code", "language": language, "text": "\n".join(code_lines)})
            continue
        heading = re.match(r"^\s*(#{1,6})\s+(.+?)\s*#*\s*$", line)
        if heading:
            blocks.append({"kind": "heading", "level": len(heading.group(1)), "text": heading.group(2).strip()})
            index += 1
            continue
        if re.fullmatch(r"\s*((\*|-|_)\s*){3,}", line):
            blocks.append({"kind": "rule"})
            index += 1
            continue
        if index + 1 < len(lines) and "|" in line and _markdown_is_table_separator(lines[index + 1]):
            headers = _markdown_table_row(line)
            index += 2
            rows: list[list[str]] = []
            while index < len(lines) and "|" in lines[index] and lines[index].strip():
                rows.append(_markdown_table_row(lines[index]))
                index += 1
            blocks.append({"kind": "table", "headers": headers, "rows": rows})
            continue
        list_match = re.match(r"^\s*([-+*]|\d+\.)\s+(.+)$", line)
        if list_match:
            ordered = list_match.group(1)[0].isdigit()
            items: list[str] = []
            while index < len(lines):
                item_match = re.match(r"^\s*([-+*]|\d+\.)\s+(.+)$", lines[index])
                if not item_match or item_match.group(1)[0].isdigit() != ordered:
                    break
                items.append(item_match.group(2).strip())
                index += 1
            blocks.append({"kind": "list", "ordered": ordered, "items": items})
            continue
        if stripped.startswith(">"):
            quotes: list[str] = []
            while index < len(lines) and lines[index].strip().startswith(">"):
                quotes.append(re.sub(r"^\s*>\s?", "", lines[index]).strip())
                index += 1
            blocks.append({"kind": "quote", "text": " ".join(quotes)})
            continue
        paragraph: list[str] = []
        while index < len(lines) and lines[index].strip():
            candidate = lines[index]
            if paragraph and (
                re.match(r"^\s*#{1,6}\s+", candidate)
                or re.match(r"^\s*(```+|~~~+)", candidate)
                or re.match(r"^\s*([-+*]|\d+\.)\s+", candidate)
                or candidate.strip().startswith(">")
            ):
                break
            paragraph.append(candidate.strip())
            index += 1
        blocks.append({"kind": "paragraph", "text": " ".join(paragraph)})
    return blocks


def _markdown_wrap(text: str, max_chars: int) -> list[str]:
    normalized = re.sub(r"\s+", " ", text.strip())
    return textwrap.wrap(normalized, width=max(1, max_chars), break_long_words=True, break_on_hyphens=False) or [""]


def _markdown_inline_markup(text: str, color: str) -> str:
    pattern = re.compile(r"`([^`]+)`|\*\*([^*]+)\*\*|__([^_]+)__|\[([^\]]+)\]\([^)]+\)|\*([^*]+)\*|_([^_]+)_")
    parts: list[str] = []
    cursor = 0

    def span(value: str, fill: str = color, weight: str | None = None, style: str | None = None, family: str | None = None) -> None:
        attrs = [f'fill="{fill}"']
        if weight:
            attrs.append(f'font-weight="{weight}"')
        if style:
            attrs.append(f'font-style="{style}"')
        if family:
            attrs.append(f'font-family="{html.escape(family, quote=True)}"')
        parts.append(f'<tspan {" ".join(attrs)}>{html.escape(value, quote=False)}</tspan>')

    for match in pattern.finditer(text):
        if match.start() > cursor:
            span(text[cursor : match.start()])
        if match.group(1) is not None:
            span(match.group(1), "#a5d6ff", family="MonaspiceKr Nerd Font Mono")
        elif match.group(2) is not None or match.group(3) is not None:
            span(match.group(2) or match.group(3), color, weight="bold")
        elif match.group(4) is not None:
            span(match.group(4), "#79c0ff")
        else:
            span(match.group(5) or match.group(6), color, style="italic")
        cursor = match.end()
    if cursor < len(text):
        span(text[cursor:])
    return "".join(parts)


def _markdown_text_element(x: float, y: float, text: str, size: int, color: str, family: str, weight: str = "normal", style: str = "normal") -> str:
    family_safe = html.escape(family, quote=True)
    markup = _markdown_inline_markup(text, color)
    return f'<text x="{x}" y="{y}" font-family="{family_safe}" font-size="{size}px" font-weight="{weight}" font-style="{style}" xml:space="preserve">{markup}</text>'


def _render_markdown_card(text: str, title: str, output_svg: Path, output_png: Path, config: dict[str, Any]) -> dict[str, Any]:
    markdown_config = config["typography"].get("markdown", {})
    code_config = config["typography"]["code"]
    family = str(markdown_config.get("font_family", "DejaVu Sans"))
    body_size = int(markdown_config.get("font_size", 17))
    line_height = max(body_size + 6, int(body_size * float(markdown_config.get("line_height", 1.45))))
    h1_size = int(markdown_config.get("h1_size", 32))
    h2_size = int(markdown_config.get("h2_size", 24))
    h3_size = int(markdown_config.get("h3_size", 20))
    meta_size = int(markdown_config.get("meta_size", 13))
    padding = int(markdown_config.get("padding", 36))
    block_gap = int(markdown_config.get("block_gap", 14))
    heading_gap = int(markdown_config.get("heading_gap", 18))
    width = max(960, int(config["layout"].get("code_width", 1120)))
    content_width = width - padding * 2
    body_chars = max(24, int((content_width - 48) / (body_size * 0.64)))
    ink = "#e6edf3"
    muted = "#a8b3c1"
    accent = "#79c0ff"
    border = _svg_color(config["palette"].get("code_stroke"), "#30363d")
    background = _svg_color(config["palette"].get("code_fill"), "#0d1117")
    panel = "#161b22"
    family_safe = html.escape(family, quote=True)
    title_safe = html.escape(title, quote=True)
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="100">',
        f'<rect width="{width - 2}" height="98" x="1" y="1" rx="10" fill="{background}" stroke="{border}"/>',
        '<circle cx="18" cy="18" r="5.5" fill="#ff5a54"/><circle cx="37" cy="18" r="5.5" fill="#e6bf29"/><circle cx="56" cy="18" r="5.5" fill="#52c12b"/>',
        f'<text x="76" y="23" fill="{muted}" font-family="{family_safe}" font-size="14" xml:space="preserve">{title_safe}</text>',
    ]
    y = padding + 42
    visual_lines = 0
    for block in _markdown_blocks(text):
        kind = block["kind"]
        if kind == "frontmatter":
            meta_value_chars = max(16, int((content_width - 200) / (meta_size * 0.65)))
            row_heights: list[int] = []
            for key, value in block["rows"]:
                value_lines = _markdown_wrap(value, meta_value_chars)
                row_heights.append(max(1, len(value_lines)) * (meta_size + 5) + 8)
            box_height = 14 + sum(row_heights)
            box_y = y - meta_size
            parts.append(f'<rect x="{padding}" y="{box_y}" width="{content_width}" height="{box_height}" rx="8" fill="{panel}" stroke="{border}"/>')
            row_y = box_y + meta_size + 8
            for (key, value), row_height in zip(block["rows"], row_heights):
                parts.append(_markdown_text_element(padding + 14, row_y, key, meta_size, accent, family, "bold"))
                value_lines = _markdown_wrap(value, meta_value_chars)
                for line_index, value_line in enumerate(value_lines):
                    parts.append(_markdown_text_element(padding + 160, row_y + line_index * (meta_size + 5), value_line, meta_size, muted, family))
                row_y += row_height
            y = box_y + box_height + block_gap
            visual_lines += sum(max(1, height // (meta_size + 5)) for height in row_heights)
        elif kind == "heading":
            level = min(3, int(block["level"]))
            size = {1: h1_size, 2: h2_size, 3: h3_size}[level]
            color = ink if level == 1 else accent if level == 2 else muted
            heading_lines = _markdown_wrap(block["text"], max(20, int((content_width - 48) / (size * 0.62))))
            for line in heading_lines:
                parts.append(_markdown_text_element(padding, y, line, size, color, family, "bold"))
                y += max(size + 5, int(size * 1.25))
            if level == 1:
                parts.append(f'<line x1="{padding}" y1="{y - 8}" x2="{padding + content_width}" y2="{y - 8}" stroke="{border}" stroke-width="1"/>')
            y += heading_gap
            visual_lines += len(heading_lines)
        elif kind == "paragraph":
            paragraph_lines = _markdown_wrap(block["text"], body_chars)
            for line in paragraph_lines:
                parts.append(_markdown_text_element(padding, y, line, body_size, muted, family))
                y += line_height
            y += block_gap
            visual_lines += len(paragraph_lines)
        elif kind == "list":
            for item_index, item in enumerate(block["items"], 1):
                prefix = f"{item_index}. " if block["ordered"] else "• "
                item_lines = _markdown_wrap(item, max(20, body_chars - len(prefix)))
                for line_index, line in enumerate(item_lines):
                    marker = prefix if line_index == 0 else " " * len(prefix)
                    parts.append(_markdown_text_element(padding, y, marker + line, body_size, muted, family))
                    y += line_height
                visual_lines += len(item_lines)
            y += block_gap
        elif kind == "quote":
            quote_lines = _markdown_wrap(block["text"], max(20, body_chars - 3))
            quote_y = y - body_size
            parts.append(f'<line x1="{padding + 2}" y1="{quote_y}" x2="{padding + 2}" y2="{quote_y + len(quote_lines) * line_height}" stroke="{accent}" stroke-width="3"/>')
            for line in quote_lines:
                parts.append(_markdown_text_element(padding + 18, y, line, body_size, muted, family, style="italic"))
                y += line_height
            y += block_gap
            visual_lines += len(quote_lines)
        elif kind == "rule":
            parts.append(f'<line x1="{padding}" y1="{y - 8}" x2="{padding + content_width}" y2="{y - 8}" stroke="{border}" stroke-width="1"/>')
            y += block_gap
        elif kind == "table":
            rows = [block["headers"], *block["rows"]]
            column_count = max((len(row) for row in rows), default=1)
            column_width = content_width / column_count
            row_line_height = max(body_size + 4, int(body_size * 1.3))
            for row_index, row in enumerate(rows):
                row = row + [""] * (column_count - len(row))
                cell_lines = [_markdown_wrap(cell, max(8, int((column_width - 28) / (body_size * 0.64)))) for cell in row]
                row_height = max(len(lines) for lines in cell_lines) * row_line_height + 12
                for column_index, lines_for_cell in enumerate(cell_lines):
                    cell_x = padding + column_index * column_width
                    fill = panel if row_index == 0 else background
                    parts.append(f'<rect x="{cell_x}" y="{y - body_size}" width="{column_width}" height="{row_height}" fill="{fill}" stroke="{border}"/>')
                    for line_index, cell_line in enumerate(lines_for_cell):
                        parts.append(_markdown_text_element(cell_x + 8, y + line_index * row_line_height, cell_line, body_size, ink if row_index == 0 else muted, family, "bold" if row_index == 0 else "normal"))
                y += row_height
                visual_lines += max(len(lines_for_cell) for lines_for_cell in cell_lines)
            y += block_gap
        elif kind == "code":
            code_size = int(code_config.get("font_size", 18))
            code_line_height = max(code_size + 6, int(code_size * 1.4))
            code_lines = _highlight_lines(block["text"], str(block["language"]), config["palette"])
            code_char_width = code_size * 0.62
            code_number_width = (len(str(max(1, len(code_lines)))) + 2) * code_char_width if code_config.get("line_numbers", True) else 0
            code_max_chars = max(24, int((content_width - 48 - code_number_width) / code_char_width))
            wrapped_code = _wrap_highlight_lines(code_lines, code_max_chars)
            code_box_y = y - code_size - 8
            code_box_height = 26 + len(wrapped_code) * code_line_height + 16
            parts.append(f'<rect x="{padding}" y="{code_box_y}" width="{content_width}" height="{code_box_height}" rx="8" fill="{background}" stroke="{border}"/>')
            parts.append(_markdown_text_element(padding + 14, code_box_y + 20, str(block["language"]), 12, muted, family, "bold"))
            code_y = code_box_y + 42
            code_digits = len(str(max(1, len(code_lines))))
            for code_line, source_line in wrapped_code:
                code_x = padding + 16
                if code_config.get("line_numbers", True):
                    number = str(source_line).rjust(code_digits) if source_line is not None else " " * code_digits
                    parts.append(_markdown_text_element(code_x, code_y, number, code_size, "#6e7681", "MonaspiceKr Nerd Font Mono"))
                    code_x += code_number_width
                parts.append(f'<text x="{code_x}" y="{code_y}" font-family="MonaspiceKr Nerd Font Mono" font-size="{code_size}px" xml:space="preserve">')
                for color, chunk in code_line:
                    parts.append(f'<tspan fill="{color}">{html.escape(chunk)}</tspan>')
                parts.append("</text>")
                code_y += code_line_height
            y = code_box_y + code_box_height + block_gap
            visual_lines += len(wrapped_code)
    height = max(100, int(y + padding))
    parts[0] = f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">'
    parts[1] = f'<rect width="{width - 2}" height="{height - 2}" x="1" y="1" rx="10" fill="{background}" stroke="{border}"/>'
    parts.extend(["</svg>"])
    svg = "".join(parts)
    output_svg.parent.mkdir(parents=True, exist_ok=True)
    output_svg.write_text(svg, encoding="utf-8")
    output_png.parent.mkdir(parents=True, exist_ok=True)
    convert = shutil_which("rsvg-convert") or shutil_which("magick") or shutil_which("convert")
    if not convert:
        raise CanvasValidationError("rsvg-convert, magick, or convert is required for Markdown PNGs")
    if Path(convert).name == "rsvg-convert":
        command = [convert, "-o", str(output_png), str(output_svg)]
    else:
        command = [convert, str(output_svg), str(output_png)] if Path(convert).name == "convert" else [convert, str(output_svg), str(output_png)]
    result = subprocess.run(command, capture_output=True, text=True, timeout=30, check=False)
    if result.returncode != 0:
        raise CanvasValidationError(f"Markdown card rasterization failed: {result.stderr.strip()}")
    return {
        "svg": str(output_svg),
        "png": str(output_png),
        "sourceSha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
        "width": width,
        "height": height,
        "sourceLines": len(text.splitlines()),
        "visualLines": visual_lines,
        "renderMode": "markdown",
    }


def render_code_card(text: str, title: str, language: str, output_svg: Path, output_png: Path, config: dict[str, Any]) -> dict[str, Any]:
    normalized_language = language.lower().strip()
    title_stem = title.lower().split(":", 1)[0]
    if normalized_language in MARKDOWN_LANGUAGES or title_stem.endswith(".md"):
        return _render_markdown_card(text, title, output_svg, output_png, config)
    return _render_source_code_card(text, title, language, output_svg, output_png, config)
def _render_source_code_card(text: str, title: str, language: str, output_svg: Path, output_png: Path, config: dict[str, Any]) -> dict[str, Any]:
    code_config = config["typography"]["code"]
    font_family = str(code_config.get("font_family", "MonaspiceKr Nerd Font Mono"))
    font_size = int(code_config.get("font_size", 18))
    line_height = max(font_size + 8, int(font_size * 1.45))
    padding = int(code_config.get("padding", 28))
    line_numbers = bool(code_config.get("line_numbers", True))
    font_weight = "bold" if bool(code_config.get("bold", False)) else "normal"
    font_style = "italic" if bool(code_config.get("italic", False)) else "normal"
    highlighted_lines = _highlight_lines(text, language, config["palette"])
    source_line_count = max(1, len(highlighted_lines))
    display_width = max(960, int(config["layout"].get("code_width", 1120)))
    char_width = font_size * 0.62
    number_width = (len(str(source_line_count)) + 2) * char_width if line_numbers else 0
    max_chars = max(32, int((display_width - padding * 2 - number_width - 40) / char_width))
    for _ in range(4):
        lines = _wrap_highlight_lines(highlighted_lines, max_chars)
        fitted_chars = max(32, int((display_width - padding * 2 - number_width - 40) / char_width))
        if fitted_chars >= max_chars:
            break
        max_chars = fitted_chars
    lines = _wrap_highlight_lines(highlighted_lines, max_chars)
    width = display_width
    height = padding * 2 + 42 + len(lines) * line_height
    bg = _svg_color(config["palette"].get("code_fill"), "#0d1117")
    stroke = _svg_color(config["palette"].get("code_stroke"), "#30363d")
    title_safe = html.escape(title, quote=True)
    family_safe = html.escape(font_family, quote=True)
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">',
        f'<rect width="{width - 2}" height="{height - 2}" x="1" y="1" rx="10" fill="{bg}" stroke="{stroke}"/>',
        '<circle cx="18" cy="18" r="5.5" fill="#ff5a54"/><circle cx="37" cy="18" r="5.5" fill="#e6bf29"/><circle cx="56" cy="18" r="5.5" fill="#52c12b"/>',
        f'<text x="76" y="23" fill="#a8b3c1" font-family="{family_safe}" font-size="14">{title_safe}</text>',
        f'<g font-family="{family_safe}" font-size="{font_size}px" font-weight="{font_weight}" font-style="{font_style}" xml:space="preserve">',
    ]
    y = padding + 38
    number_digits = len(str(source_line_count))
    for line, source_line in lines:
        x = padding
        if line_numbers:
            number = str(source_line).rjust(number_digits) if source_line is not None else " " * number_digits
            parts.append(f'<text x="{x}" y="{y}" fill="#6e7681">{html.escape(number)}</text>')
            x += number_width
        parts.append(f'<text x="{x}" y="{y}">')
        if not line:
            parts.append('<tspan fill="#e6edf3"> </tspan>')
        else:
            for color, chunk in line:
                parts.append(f'<tspan fill="{color}">{html.escape(chunk)}</tspan>')
        parts.append('</text>')
        y += line_height
    parts.extend(['</g>', '</svg>'])
    svg = "".join(parts)
    output_svg.parent.mkdir(parents=True, exist_ok=True)
    output_svg.write_text(svg, encoding="utf-8")
    output_png.parent.mkdir(parents=True, exist_ok=True)
    convert = shutil_which("rsvg-convert") or shutil_which("magick") or shutil_which("convert")
    if not convert:
        raise CanvasValidationError("rsvg-convert, magick, or convert is required for code-card PNGs")
    if Path(convert).name == "rsvg-convert":
        command = [convert, "-o", str(output_png), str(output_svg)]
    else:
        command = [convert, str(output_svg), str(output_png)] if Path(convert).name == "convert" else [convert, str(output_svg), str(output_png)]
    result = subprocess.run(command, capture_output=True, text=True, timeout=30, check=False)
    if result.returncode != 0:
        raise CanvasValidationError(f"code-card rasterization failed: {result.stderr.strip()}")
    return {
        "svg": str(output_svg),
        "png": str(output_png),
        "sourceSha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
        "width": width,
        "height": height,
        "sourceLines": source_line_count,
        "visualLines": len(lines),
        "renderMode": "code",
    }


def shutil_which(name: str) -> str | None:
    for directory in os.environ.get("PATH", "").split(os.pathsep):
        candidate = Path(directory) / name
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


def _source_text(code: dict[str, Any], ir: dict[str, Any]) -> tuple[str, str, str]:
    title = str(code.get("title") or code.get("sourcePath") or code.get("language") or "source")
    language = str(code.get("language") or "text")
    if code.get("text") is not None:
        return str(code["text"]), title, language
    source_path = code.get("sourcePath")
    if not isinstance(source_path, str) or not source_path:
        raise CanvasValidationError("code requires text or sourcePath")
    root = Path(str(ir.get("sourceRoot") or Path.cwd())).expanduser().resolve()
    path = (root / source_path).resolve()
    if (ir["canvas"].get("view") or ir.get("sourceRoot")) and not path.is_relative_to(root):
        raise CanvasValidationError("code source must stay under sourceRoot")
    if not path.is_file():
        raise CanvasValidationError(f"code source does not exist: {path}")
    lines = path.read_text(encoding="utf-8").splitlines()
    start = int(code.get("start", 1))
    end = int(code.get("end", len(lines)))
    if start < 1 or end < start or end > len(lines):
        raise CanvasValidationError(f"invalid code range for {path}: {start}-{end}")
    return "\n".join(lines[start - 1 : end]) + "\n", f"{path.name}:{start}-{end}", language


def _node_text(node: dict[str, Any], locale: str) -> str:
    label = _localized_value(node, "label", locale) or str(node.get("text") or "")
    lines = [_truncate(label, 120)]
    kind = _display_kind(node, locale)
    if kind:
        lines.append(f"[{_truncate(kind, 40)}]")
    if node.get("status"):
        status_prefix = "статус" if locale == "ru" else "status"
        lines.append(f"{status_prefix}: {_truncate(_display_status(node, locale), 30)}")
    summary = _localized_value(node, "summary", locale)
    if summary:
        lines.append(_truncate(summary, 240))
    if node.get("source"):
        lines.append(_truncate(str(node["source"]), 180))
    return "\n".join(lines)


def _layout_nodes(ir: dict[str, Any], config: dict[str, Any], code_ids: set[str], code_sizes: dict[str, dict[str, float]] | None = None) -> tuple[dict[str, dict[str, float]], list[tuple[str, list[dict[str, Any]]]], dict[str, float]]:
    layout = config["layout"]
    padding = float(layout["padding"])
    header = _header_metrics(config)["header_height"]
    node_width = float(layout["node_width"])
    node_height = float(layout["node_height"])
    column_gap = float(layout["column_gap"])
    row_gap = float(layout["row_gap"])
    code_width = float(layout.get("code_width", node_width))
    code_gap = float(layout.get("code_gap", 35))
    code_sizes = code_sizes or {}
    code_height = float(layout.get("code_height", 1150))
    max_columns = max(1, int(layout["max_columns"]))
    groups: dict[str, list[dict[str, Any]]] = {}
    for node in ir["nodes"]:
        groups.setdefault(str(node.get("group") or "Nodes"), []).append(node)
    group_list = [(name, values) for name, values in groups.items()]
    column_width = max(node_width, code_width) if code_ids else node_width
    band_heights: dict[int, float] = {}
    for group_index, (_group_name, values) in enumerate(group_list):
        band = group_index // max_columns
        height = 0.0
        for node in values:
            height += node_height + row_gap
            if node["id"] in code_ids:
                card = code_sizes.get(node["id"], {})
                height += float(card.get("height", code_height)) + code_gap
        band_heights[band] = max(band_heights.get(band, 0.0), height)
    band_offsets: dict[int, float] = {}
    next_y = header
    for band in range(max(band_heights.keys(), default=-1) + 1):
        band_offsets[band] = next_y
        next_y += band_heights[band] + row_gap

    positions: dict[str, dict[str, float]] = {}
    max_x = padding
    max_y = header
    for group_index, (_group_name, values) in enumerate(group_list):
        column = group_index % max_columns
        band = group_index // max_columns
        x = padding + column * (column_width + column_gap)
        cursor_y = band_offsets[band]
        for node in values:
            geometry = node.get("geometry") or {}
            x_pos = float(geometry.get("x", x))
            y_pos = float(geometry.get("y", cursor_y))
            width = float(geometry.get("width", node_width))
            height = float(geometry.get("height", node_height))
            has_code = node["id"] in code_ids
            card = code_sizes.get(node["id"], {}) if has_code else {}
            card_width = float(card.get("width", code_width)) if has_code else width
            card_height = float(card.get("height", code_height)) if has_code else 0.0
            positions[node["id"]] = {"x": x_pos, "y": y_pos, "w": width, "h": height}
            max_x = max(max_x, x_pos + card_width)
            max_y = max(max_y, y_pos + height + (card_height + code_gap if has_code else 0))
            cursor_y = y_pos + height + row_gap + (card_height + code_gap if has_code else 0)
    if ir["canvas"].get("view") and layout.get("direction") == "TB" and not code_ids:
        for index, (_, values) in enumerate(group_list):
            for column, node in enumerate(values):
                if not node.get("geometry"):
                    positions[node["id"]].update(x=padding + column * (node_width + column_gap),
                                                 y=header + index * (node_height + row_gap))
    return positions, group_list, {"x": 0, "y": 0, "w": max_x + padding, "h": max_y + padding}

def _unique_numbers(values: list[float]) -> list[float]:
    result: list[float] = []
    for value in sorted(values):
        if not result or abs(value - result[-1]) > 0.5:
            result.append(value)
    return result


def _segment_clear(start: tuple[float, float], end: tuple[float, float], obstacles: list[tuple[float, float, float, float]], clearance: float = 24.0) -> bool:
    x1, y1 = start
    x2, y2 = end
    if abs(x1 - x2) > 0.001 and abs(y1 - y2) > 0.001:
        return False
    if abs(y1 - y2) <= 0.001:
        lo, hi = sorted((x1, x2))
        for x, y, width, height in obstacles:
            if y - clearance < y1 < y + height + clearance and x - clearance < hi and lo < x + width + clearance:
                return False
    else:
        lo, hi = sorted((y1, y2))
        for x, y, width, height in obstacles:
            if x - clearance < x1 < x + width + clearance and y - clearance < hi and lo < y + height + clearance:
                return False
    return True


def _path_clear(points: list[tuple[float, float]], obstacles: list[tuple[float, float, float, float]]) -> bool:
    return all(_segment_clear(start, end, obstacles) for start, end in zip(points, points[1:]))


def _edge_obstacles(ir: dict[str, Any], positions: dict[str, dict[str, float]], code_ids: set[str], layout: dict[str, Any], source_id: str, target_id: str, code_sizes: dict[str, dict[str, float]] | None = None) -> list[tuple[float, float, float, float]]:
    code_sizes = code_sizes or {}
    code_width = float(layout.get("code_width", layout["node_width"]))
    code_height = float(layout.get("code_height", 1150))
    code_gap = float(layout.get("code_gap", 35))
    obstacles: list[tuple[float, float, float, float]] = []
    for node in ir["nodes"]:
        node_id = node["id"]
        pos = positions[node_id]
        if node_id not in {source_id, target_id}:
            obstacles.append((pos["x"], pos["y"], pos["w"], pos["h"]))
        if node_id in code_ids:
            card = code_sizes.get(node_id, {})
            image_width = float(card.get("width", code_width))
            image_height = float(card.get("height", code_height))
            obstacles.append((pos["x"], pos["y"] + pos["h"] + code_gap, image_width, image_height))
        if node.get("image"):
            image_width = float(node["image"].get("width", pos["w"]))
            obstacles.append((pos["x"], pos["y"], image_width, pos["h"]))
    return obstacles


def _edge_path(source: dict[str, float], target: dict[str, float], obstacles: list[tuple[float, float, float, float]]) -> list[tuple[float, float]]:
    source_center = (source["x"] + source["w"] / 2, source["y"] + source["h"] / 2)
    target_center = (target["x"] + target["w"] / 2, target["y"] + target["h"] / 2)
    dx = target_center[0] - source_center[0]
    dy = target_center[1] - source_center[1]
    if abs(dx) >= abs(dy):
        forward = dx >= 0
        start = (source["x"] + source["w"] if forward else source["x"], source_center[1])
        end = (target["x"] if forward else target["x"] + target["w"], target_center[1])
    else:
        forward = dy >= 0
        start = (source_center[0], source["y"] + source["h"] if forward else source["y"])
        end = (target_center[0], target["y"] if forward else target["y"] + target["h"])

    candidates: list[list[tuple[float, float]]] = []
    if abs(start[0] - end[0]) <= 0.001 or abs(start[1] - end[1]) <= 0.001:
        candidates.append([start, end])
    x_channels = _unique_numbers(
        [start[0], end[0]]
        + [x - 32 for x, _y, _w, _h in obstacles]
        + [x + width + 32 for x, _y, width, _h in obstacles]
    )
    y_channels = _unique_numbers(
        [start[1], end[1]]
        + [y - 32 for _x, y, _w, _h in obstacles]
        + [y + height + 32 for _x, y, _w, height in obstacles]
    )
    for channel in x_channels:
        candidates.append([start, (channel, start[1]), (channel, end[1]), end])
    for channel in y_channels:
        candidates.append([start, (start[0], channel), (end[0], channel), end])

    valid: list[list[tuple[float, float]]] = []
    for points in candidates:
        compact = [points[0]]
        for point in points[1:]:
            if point != compact[-1]:
                compact.append(point)
        if _path_clear(compact, obstacles):
            valid.append(compact)
    if not valid:
        return [start, end]
    return min(
        valid,
        key=lambda points: (
            sum(abs(a[0] - b[0]) + abs(a[1] - b[1]) for a, b in zip(points, points[1:]))
            + max(0, len(points) - 2) * 80,
            len(points),
        ),
    )


def _routed_edge_edits(edge: dict[str, Any], path: list[tuple[float, float]], color: str, locale: str) -> list[dict[str, Any]]:
    edits: list[dict[str, Any]] = []
    label = _truncate(_localized_value(edge, "label", locale), 120)
    for index, (start, end) in enumerate(zip(path, path[1:]), 1):
        last = index == len(path) - 1
        edit: dict[str, Any] = {
            "op": "add",
            "type": "arrow" if last else "line",
            "ref": f"edge:{edge['id']}:part:{index}",
            "from_point": [start[0], start[1]],
            "to_point": [end[0], end[1]],
            "color": color,
            "width": 2,
        }
        if last:
            edit.update({"text": label, "end_head": "filled", "route": "straight"})
        edits.append(edit)
    return edits


def _project_info(ir, specification):
    canvas = ir["canvas"]
    project = _text(canvas.get("project"), "canvas.project", 150)
    result = {"project": project, "view": canvas["view"], "mapId": _text(canvas.get("id"), "canvas.id", 150)}
    if specification is not None:
        if canvas["view"] != "changes" or specification.get("view") != "specification" or specification.get("project") != project:
            raise CanvasValidationError("comparison requires the same project's specification")
        planned = {e["ref"][5:] for e in specification["edits"] if (e.get("ref") or "").startswith("node:")
                   and e.get("insight", {}).get("status") in ("planned", "verified")}
        actual = {n["id"] for n in ir["nodes"] if _node_status(n) in ("new", "changed", "removed", "verified")}
        result["comparison"] = {"missing": sorted(planned - actual), "extra": sorted(actual - planned),
                                "matched": sorted(planned & actual), "revision": specification.get("sourceRevision")}
    return result


def _insight(node, ir, locale, old):
    info = {"label": _localized_value(node, "label", locale), "status": _node_status(node),
            "summary": _localized_value(node, "summary", locale), "links": []}
    for key in ("decisions", "criteria", "risks", "checks", "alternatives"):
        items = node.get(key, [])
        if not isinstance(items, list):
            raise CanvasValidationError(f"{key} must be an array")
        prior = old.get("decisions", []) if key == "decisions" else []
        info[key] = list(dict.fromkeys(_text(v, key, 1000) for v in [*prior, *items]))
    for edge in ir.get("edges", []):
        if node["id"] in (edge["source"], edge["target"]):
            info["links"].append({"from": edge["source"], "to": edge["target"],
                                  "label": _localized_value(edge, "label", locale)})
    anchor = node.get("anchor")
    if anchor is not None:
        if not isinstance(anchor, dict) or not ir.get("sourceRoot"):
            raise CanvasValidationError("anchor requires an object and sourceRoot")
        rel = _safe_relative_path(anchor.get("path"), "anchor.path")
        root = Path(ir["sourceRoot"]).expanduser().resolve()
        source = (root / rel).resolve()
        if not source.is_relative_to(root) or not source.is_file():
            raise CanvasValidationError(f"invalid source anchor: {rel}")
        data = source.read_bytes()
        line = anchor.get("line", 1)
        if type(line) is not int or not 1 <= line <= len(data.splitlines()):
            raise CanvasValidationError(f"invalid line: {rel}")
        info["anchor"] = {"root": str(root), "path": rel, "line": line, "sha256": hashlib.sha256(data).hexdigest()}
    return info


def _restore_positions(positions, previous, layout, sizes):
    saved = {}
    for edit in previous.get("edits", []):
        ref = edit.get("ref") or ""
        if ref.startswith("node:") and ref[5:] in positions:
            pos = saved.setdefault(ref[5:], positions[ref[5:]])
            for key in ("x", "y", "w", "h"):
                if edit.get(key) is not None:
                    pos[key] = _finite_number(edit[key], key, 1 if key in ("w", "h") else None)
    taken = []

    def reserve(key, pos, movable):
        card = sizes.get(key, {})
        width = max(pos["w"], card.get("width", 0))
        height = pos["h"] + (card["height"] + layout["code_gap"] if card else 0)
        if movable:
            while True:
                below = max((y + h + layout["row_gap"] for x, y, w, h in taken
                             if x < pos["x"] + width and x + w > pos["x"] and
                             y < pos["y"] + height and y + h > pos["y"]), default=None)
                if below is None:
                    break
                pos["y"] = below
        taken.append((pos["x"], pos["y"], width, height))

    for key, pos in saved.items():
        reserve(key, pos, False)
    for key, pos in positions.items():
        if key not in saved:
            reserve(key, pos, True)
    pad = layout["padding"]
    x0 = min(0, min(x for x, y, w, h in taken) - pad)
    y0 = min(0, min(y for x, y, w, h in taken) - pad)
    return {"x": x0, "y": y0, "w": max(x + w for x, y, w, h in taken) + pad - x0,
            "h": max(y + h for x, y, w, h in taken) + 2 * pad - y0}


def compile_canvas(ir: dict[str, Any], output_path: Path, config_path: Path | None = None, *, specification=None) -> dict[str, Any]:
    validate_ir(ir)
    view = ir["canvas"].get("view")
    config = load_config(config_path, view)
    meta = _project_info(ir, specification) if view else {}
    previous = {}
    if specification is not None and not view:
        raise CanvasValidationError("--spec requires a changes view")
    if view and output_path.exists():
        previous = json.loads(output_path.read_text(encoding="utf-8"))
        if any(previous.get(k) != meta[k] for k in ("project", "view", "mapId")):
            raise CanvasValidationError("refusing to overwrite an unrelated board")
    old_info = {e.get("ref"): e["insight"] for e in previous.get("edits", []) if e.get("insight")}
    locale = _effective_locale(ir, config)
    output_path = output_path.expanduser().resolve()
    project_root = output_path.parent
    project_root.mkdir(parents=True, exist_ok=True)
    palette = config["palette"]
    code_nodes = {node["id"]: node for node in ir["nodes"] if node.get("code") is not None}
    if view == "specification" and not config.get("show_code", False):
        code_nodes = {}
    insights = {n["id"]: _insight(n, ir, locale, old_info.get(f"node:{n['id']}", {}))
                for n in ir["nodes"]} if view else {}
    edits: list[dict[str, Any]] = []
    padding = float(config["layout"]["padding"])
    card_manifest: list[dict[str, Any]] = []
    card_paths: dict[str, str] = {}
    card_sizes: dict[str, dict[str, float]] = {}
    ids = set()
    for node_id, node in code_nodes.items():
        card_id = str(node["code"].get("id") or node_id)
        if not re.fullmatch(r"[\w.-]+", card_id) or card_id in (".", "..") or card_id in ids:
            raise CanvasValidationError(f"invalid or duplicate code card id: {card_id}")
        ids.add(card_id)
    for node_id, node in code_nodes.items():
        code = node["code"]
        text, title, language = _source_text(code, ir)
        card_id = str(code.get("id") or node_id)
        card_dir = project_root / "code-cards"
        if card_dir.is_symlink() or any((card_dir / f"{card_id}.{ext}").is_symlink() for ext in ("svg", "png", "txt")):
            raise CanvasValidationError("code card output cannot be a symlink")
        svg_path = card_dir / f"{card_id}.svg"
        png_path = card_dir / f"{card_id}.png"
        txt_path = card_dir / f"{card_id}.txt"
        txt_path.parent.mkdir(parents=True, exist_ok=True)
        txt_path.write_text(text, encoding="utf-8")
        card = render_code_card(text, title, language, svg_path, png_path, config)
        card["id"] = card_id
        card["language"] = language
        card["input"] = str(txt_path)
        card_manifest.append(card)
        card_paths[node_id] = f"code-cards/{card_id}.png"
        card_sizes[node_id] = {"width": float(card["width"]), "height": float(card["height"])}

    positions, groups, bounds = _layout_nodes(ir, config, set(code_nodes), card_sizes)
    if view:
        bounds = _restore_positions(positions, previous, config["layout"], card_sizes)
    header = _header_metrics(config)
    canvas_title = _localized_value(ir["canvas"], "title", locale)
    canvas_subtitle = _localized_value(ir["canvas"], "subtitle", locale)
    edits.append({"op": "add", "type": "text", "ref": "title", "x": padding, "y": padding, "w": bounds["w"] - padding * 2, "text": canvas_title, "color": palette["ink"], **_typography(config, "title")})
    if canvas_subtitle:
        edits.append({"op": "add", "type": "text", "ref": "subtitle", "x": padding, "y": padding + header["subtitle_offset"], "w": bounds["w"] - padding * 2, "text": _truncate(canvas_subtitle, 500), "color": palette["muted"], **_typography(config, "subtitle")})
    for group_name, values in groups:
        first = min((positions[n["id"]] for n in values), key=lambda p: (p["y"], p["x"]))
        group_label = _display_group(values[0], locale)
        edits.append({"op": "add", "type": "text", "ref": f"group:{group_name}", "x": first["x"], "y": first["y"] - header["section_label_gap"], "w": first["w"], "text": group_label, "color": palette["accent"], **_typography(config, "section")})

    for node in ir["nodes"]:
        pos = positions[node["id"]]
        status = _node_status(node)
        color = palette.get(status, palette.get(STATUS_COLORS.get(status, "ink"), palette["ink"]))
        ref = f"node:{node['id']}"
        edits.append({
            "op": "add", "type": str(node.get("shape") or "rect"), "ref": ref,
            "x": pos["x"], "y": pos["y"], "w": pos["w"], "h": pos["h"],
            "text": _node_text(node, locale), "color": color, "fill": palette.get("card_fill", "none"),
            "width": 2, "align": "center", "valign": "middle", **_typography(config, "node"),
        })
        if view:
            edits[-1]["insight"] = insights[node["id"]]
        if node["id"] in card_paths:
            image_y = pos["y"] + pos["h"] + float(config["layout"].get("code_gap", 35))
            edits.append({"op": "add", "type": "image", "ref": f"image:{node['id']}", "path": card_paths[node["id"]], "x": pos["x"], "y": image_y, "w": card_sizes[node["id"]]["width"]})
        if node.get("image"):
            image = node["image"]
            edits.append({"op": "add", "type": "image", "ref": f"asset:{node['id']}", "path": _safe_relative_path(image["path"], f"nodes[{node['id']}].image.path"), "x": pos["x"], "y": pos["y"], "w": float(image.get("width", pos["w"]))})

    routed_edges: list[tuple[dict[str, Any], list[tuple[float, float]], str]] = []
    route_min_x, route_min_y = bounds["x"], bounds["y"]
    route_max_x, route_max_y = bounds["x"] + bounds["w"], bounds["y"] + bounds["h"]
    for edge in ir["edges"]:
        source = positions[edge["source"]]
        target = positions[edge["target"]]
        edge_color = palette.get(edge.get("status", "muted"), palette["muted"])
        path = _edge_path(
            source,
            target,
            _edge_obstacles(ir, positions, set(code_nodes), config["layout"], edge["source"], edge["target"], card_sizes),
        )
        routed_edges.append((edge, path, edge_color))
        for x, y in path:
            route_min_x = min(route_min_x, x)
            route_min_y = min(route_min_y, y)
            route_max_x = max(route_max_x, x)
            route_max_y = max(route_max_y, y)
    if route_min_x < bounds["x"]:
        bounds["x"] = route_min_x - padding
    if route_min_y < bounds["y"]:
        bounds["y"] = route_min_y - padding
    bounds["w"] = max(bounds["w"], route_max_x + padding - bounds["x"])
    bounds["h"] = max(bounds["h"], route_max_y + padding - bounds["y"])
    for edge, path, edge_color in routed_edges:
        edits.extend(_routed_edge_edits(edge, path, edge_color, locale))

    provenance = ir.get("provenance") if isinstance(ir.get("provenance"), dict) else {}
    note = _localized_value(provenance, "summary", locale) if provenance else ""
    if note:
        edits.append({"op": "add", "type": "text", "ref": "provenance", "x": padding, "y": bounds["h"] - padding - 24, "w": bounds["w"] - padding * 2, "text": _truncate(note, 600), "color": palette["muted"], **_typography(config, "note")})
    edits.append({"op": "show", "x": bounds["x"], "y": bounds["y"], "w": bounds["w"], "h": bounds["h"]})

    if view:
        meta["generatedRefs"] = [e["ref"] for e in edits if e.get("ref")]
        owned = set(previous.get("generatedRefs", []))
        manual = [e for e in previous.get("edits", [])
                  if e["op"] != "show" and e.get("ref") not in owned]
        edits[-1:-1] = manual
    document = {
        **meta,
        "format": "tern-canvas",
        "version": 1,
        "title": canvas_title,
        "look": config["look"],
        "paper": config["paper"],
        "locale": locale,
        "sourceRevision": ir.get("provenance", {}).get("revision") if isinstance(ir.get("provenance"), dict) else None,
        "irSchema": "tern.canvas.ir@1",
        "edits": edits,
    }
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=project_root, delete=False) as tmp:
        json.dump(document, tmp, ensure_ascii=False, indent=2)
        tmp.write("\n")
    os.replace(tmp.name, output_path)
    manifest = {
        "format": "tern-canvas-build",
        "version": 1,
        "canvas": str(output_path),
        "locale": locale,
        "bounds": bounds,
        "nodes": len(ir["nodes"]),
        "edges": len(ir["edges"]),
        "edits": len(edits),
        "codeCards": card_manifest,
        "canvasSha256": hashlib.sha256(output_path.read_bytes()).hexdigest(),
    }
    return {"document": document, "bounds": bounds, "manifest": manifest}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--spec", type=Path, help="Compare changes to a project specification board")
    args = parser.parse_args(argv)
    try:
        ir = json.loads(args.ir.read_text(encoding="utf-8"))
        spec = json.loads(args.spec.read_text(encoding="utf-8")) if args.spec else None
        result = compile_canvas(ir, args.output, args.config, specification=spec)
        if args.manifest:
            args.manifest.parent.mkdir(parents=True, exist_ok=True)
            args.manifest.write_text(json.dumps(result["manifest"], ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(result["manifest"], ensure_ascii=False, indent=2))
        return 0
    except (OSError, json.JSONDecodeError, CanvasValidationError) as exc:
        print(f"build_canvas: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
