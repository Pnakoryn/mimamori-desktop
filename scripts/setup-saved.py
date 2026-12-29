"""setup-saved.py <mimamori.db>: the player and the library folders that setup saved."""

import json
import sqlite3
import sys

c = sqlite3.connect(sys.argv[1])
settings = dict(c.execute("SELECT key, value_json FROM settings WHERE key LIKE 'player.%'"))
folders = [r[0] for r in c.execute("SELECT path FROM library_roots")]
print(*(json.loads(settings[k]) for k in ("player.kind", "player.path")), *folders, sep="|")
