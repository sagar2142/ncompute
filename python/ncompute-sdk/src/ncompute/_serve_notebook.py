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


def main(argv: list[str]) -> int:
    port = int(argv[0]) if argv else 8888
    token = os.environ.get("NC_NOTEBOOK_TOKEN") or secrets.token_hex(24)
    dirs = {
        "HOME": "/tmp/home",
        "JUPYTER_RUNTIME_DIR": "/tmp/jupyter/runtime",
        "JUPYTER_DATA_DIR": "/tmp/jupyter/data",
        "JUPYTER_CONFIG_DIR": "/tmp/jupyter/config",
        "IPYTHONDIR": "/tmp/ipython",
        "JUPYTERLAB_SETTINGS_DIR": "/tmp/jupyter/lab/user-settings",
        "JUPYTERLAB_WORKSPACES_DIR": "/tmp/jupyter/lab/workspaces",
        "MPLCONFIGDIR": "/tmp/matplotlib",
    }
    for key, path in dirs.items():
        os.environ.setdefault(key, path)
        os.makedirs(os.environ[key], exist_ok=True)
    # Packages installed with --target keep JupyterLab's assets and extensions under share/.
    share = os.path.join(ENV, "share", "jupyter")
    if os.path.isdir(share):
        os.environ["JUPYTER_PATH"] = share + (os.pathsep + os.environ["JUPYTER_PATH"] if os.environ.get("JUPYTER_PATH") else "")
        if os.path.isdir(os.path.join(share, "lab")):
            os.environ.setdefault("JUPYTERLAB_DIR", os.path.join(share, "lab"))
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
