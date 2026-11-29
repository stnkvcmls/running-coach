"""Make the Python original answer `/static` and `/assets` the way the Docker image (Linux) does, on a Windows dev box.

The Rust file server reproduces the LINUX behaviour of Starlette's `StaticFiles` / `FileResponse` (rust/app/src/routes/
files.rs), and the proof (`compare_routes.py` over `requests/static.txt`) runs the original on the developer's machine,
which may be Windows. Two things there would differ for reasons that have nothing to do with the port:

1. `mimetypes.guess_type` reads the Windows registry (`.js` is `application/javascript` there, `text/javascript` in the
   Python builtin table that Docker's slim image ends up with). `use_builtin_mime_types()` resets it to the builtin
   tables, which is what `rust/tools/gen_mime_table.py` froze into the Rust build.
2. Paths: `os.path` is `ntpath` (`\\` separates, `C:` is a drive, case does not matter, `con`/`nul` are devices, names
   may end in a dot). `use_linux_paths(app)` hands `starlette.staticfiles` a stand-in for `os` with POSIX path rules
   and a `stat` that only finds names that exist with EXACTLY that spelling and no Windows-only characters, and gives
   the mounts relative directories (POSIX `realpath` cannot take `C:\\...`). A request path with `\\`, `:`, another
   case or a trailing dot is then a plain 404, as on Linux.

Used by `run_original.py` on Windows only; nothing here changes the app's own code.
"""
import mimetypes
import os
import posixpath

_FOREIGN = '\\:*?"<>|'


def use_builtin_mime_types():
    mimetypes.init()
    mimetypes._db = mimetypes.MimeTypes()  # builtin tables: no registry, no /etc/mime.types


class _LinuxOs:
    """`os` as `starlette.staticfiles` uses it, on Linux."""

    path = posixpath

    def __getattr__(self, name):
        return getattr(os, name)

    @staticmethod
    def stat(path, *args, **kwargs):
        text = os.fspath(path)
        cwd = os.getcwd()
        if text.startswith(cwd + "/"):  # what posixpath.realpath makes of a relative mount directory
            current = cwd
            for name in text[len(cwd) + 1:].split("/"):
                if not name:
                    continue
                if any(c in name for c in _FOREIGN) or name.endswith((".", " ")):
                    raise FileNotFoundError(name)
                if name not in os.listdir(current):  # exact spelling only (NotADirectoryError for a file)
                    raise FileNotFoundError(name)
                current = current + os.sep + name
        return os.stat(path, *args, **kwargs)


def use_linux_paths(app):
    from starlette.routing import Mount
    import starlette.staticfiles as staticfiles

    staticfiles.os = _LinuxOs()
    for route in app.routes:
        if isinstance(route, Mount) and isinstance(route.app, staticfiles.StaticFiles):
            relative = os.path.relpath(route.app.directory).replace(os.sep, "/")
            route.app.directory = relative
            route.app.all_directories = [relative]
