"""Агент узла для NeuroLaB на ПК хаба: команды «Агента ПК» на local_pc (127.0.0.1:8766).

Хабу этот агент не нужен (pc_primary снимает телеметрию сам), поэтому он слушает
только 127.0.0.1 и в тейлнете не виден — дубль узла, как 25.09, не появится.
Секрет кластера читается из data/secrets.json при запуске и в файлах/задаче не хранится.
Запускается pythonw из задачи планировщика (local_agent.ps1 -Install), вывод — data/local_agent.log.

    pythonw local_agent_run.py [путь к node_agent.py]
"""
import json
import os
import runpy
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
AGENT = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(os.environ["LOCALAPPDATA"]) / "BlackFoxAgent" / "node_agent.py"
PORT = "8766"

log = open(ROOT / "data" / "local_agent.log", "a", encoding="utf-8", buffering=1)
sys.stdout = sys.stderr = log
secret = json.loads((ROOT / "data" / "secrets.json").read_text(encoding="utf-8-sig")).get("agent_secret") or ""
if not secret:
    sys.exit("[local_agent] нет agent_secret в data/secrets.json — агент без подписи не запускается")
os.environ["BLACKFOX_SECRET"] = secret
sys.argv = [str(AGENT), PORT, "--bind", "127.0.0.1"]
runpy.run_path(str(AGENT), run_name="__main__")
