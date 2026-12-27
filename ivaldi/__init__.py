from pathlib import Path

from ivaldi._ivaldi import application, build, install, main, run, version  # ty: ignore[import-not-found]

location = Path(__file__).parent
usage = "Usage: ivaldi {build,install,run} [args ...]"

__all__ = ["application", "build", "install", "location", "main", "run", "usage", "version"]
