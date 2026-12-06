import json
from pathlib import Path

from app.routes import ROUTES

Path("route-manifest.json").write_text(json.dumps(ROUTES) + "\n", encoding="utf-8")
