"""Start JupyterLab as a service job (`ncompute notebook`).

The sandbox's root is read-only and its home does not exist: Jupyter's runtime, settings and
IPython files go to /tmp, notebooks to /nc/out (saved as the job's files when the notebook is
stopped). JupyterLab and the kernel come from the job's packages (/nc/in/env); the token is
``NC_NOTEBOOK_TOKEN``. Listens on 127.0.0.1 only: the Ncompute app forwards a port of your
computer to it.

    python _serve_notebook.py [PORT]
"""

from __future__ import annotations

import os
import secrets
import sys

ENV = "/nc/in/env"
DIRS = {
    "HOME": "/tmp/home",
    "JUPYTER_RUNTIME_DIR": "/tmp/jupyter/runtime",
    "JUPYTER_DATA_DIR": "/tmp/jupyter/data",
    "JUPYTER_CONFIG_DIR": "/tmp/jupyter/config",
    "IPYTHONDIR": "/tmp/ipython",
    "JUPYTERLAB_SETTINGS_DIR": "/tmp/jupyter/lab/user-settings",
    "JUPYTERLAB_WORKSPACES_DIR": "/tmp/jupyter/lab/workspaces",
    "MPLCONFIGDIR": "/tmp/matplotlib",
}


def _writable(path: str) -> bool:
    try:
        os.makedirs(path, exist_ok=True)
    except OSError:
        return False
    return os.access(path, os.W_OK)


def prepare_dirs(dirs: dict[str, str]) -> None:
    """Point each variable at a directory Jupyter can write. A directory already set is kept
    when it is usable; the sandbox user's own home is not (``HOME=/nonexistent``, from the
    image's /etc/passwd, on a read-only root), so it is replaced like a missing one."""
    for key, path in dirs.items():
        chosen = os.environ.get(key)
        if not chosen or not _writable(chosen):
            os.makedirs(path, exist_ok=True)
            chosen = path
        os.environ[key] = chosen


def _prepend(key: str, path: str) -> None:
    rest = os.environ.get(key)
    os.environ[key] = path + (os.pathsep + rest if rest else "")


def use_env_paths(env: str) -> None:
    """Packages installed with ``pip --target`` keep JupyterLab's assets under share/jupyter
    (a data path) and the files that switch server extensions on, such as terminals, under
    etc/jupyter (a config path). Jupyter looks in neither unless told to."""
    share = os.path.join(env, "share", "jupyter")
    if os.path.isdir(share):
        _prepend("JUPYTER_PATH", share)
        if os.path.isdir(os.path.join(share, "lab")):
            os.environ.setdefault("JUPYTERLAB_DIR", os.path.join(share, "lab"))
    etc = os.path.join(env, "etc", "jupyter")
    if os.path.isdir(etc):
        _prepend("JUPYTER_CONFIG_PATH", etc)


def main(argv: list[str]) -> int:
    port = int(argv[0]) if argv else 8888
    token = os.environ.get("NC_NOTEBOOK_TOKEN") or secrets.token_hex(24)
    prepare_dirs(DIRS)
    use_env_paths(ENV)
    try:
        from jupyterlab.labapp import main as lab
    except ImportError:
        sys.exit("JupyterLab is not installed: start the notebook with the jupyterlab package")
    print(f"starting JupyterLab on port {port}; notebooks are saved in /nc/out", flush=True)
    sys.argv = [
        "jupyter-lab",
        "--no-browser",
        "--ServerApp.ip=127.0.0.1",
        f"--ServerApp.port={port}",
        "--ServerApp.port_retries=0",
        "--ServerApp.root_dir=/nc/out",
        f"--IdentityProvider.token={token}",
        "--LabApp.news_url=",
        "--LabApp.check_for_updates_class=jupyterlab.NeverCheckForUpdate",
    ]
    return lab()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
