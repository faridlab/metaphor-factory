from pathlib import Path

text = Path("guide.md").read_text()
raise SystemExit(not ("`tool --preview`" in text and "empty" in text.lower() and "No records" in text))
