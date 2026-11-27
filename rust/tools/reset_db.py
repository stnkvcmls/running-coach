"""Reset the recording DB to the committed perf seed, migrated to head."""
import shutil, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REC = ROOT / "rust" / ".record"
REC.mkdir(parents=True, exist_ok=True)
db = REC / "running_coach.db"
for suffix in ("", "-wal", "-shm"):
    p = Path(str(db) + suffix)
    if p.exists():
        p.unlink()
shutil.copy(ROOT / "perf" / "perf.db", db)
sys.path.insert(0, str(ROOT))
from alembic import command
from alembic.config import Config
cfg = Config(str(ROOT / "alembic.ini"))
cfg.set_main_option("sqlalchemy.url", f"sqlite:///{db}")
cfg.set_main_option("script_location", str(ROOT / "alembic"))
command.upgrade(cfg, "head")
