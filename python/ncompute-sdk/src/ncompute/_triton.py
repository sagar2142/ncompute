"""``torch.compile`` inside a job (the CUDA image sets ``TRITON_CACHE_MANAGER`` to this).

PyTorch's compiler writes programs for the graphics card with Triton. Those are data, which a job
may keep in ``/tmp``. Triton's own driver is the exception: a small C library that it compiles on
first use, and a job has no C compiler and may not run what it writes. So the driver is compiled
when the image is built (``python _triton.py``), and Triton finds it here.
"""

from __future__ import annotations

import os
import subprocess
import sysconfig
import tempfile

from triton.runtime.cache import FileCacheManager

BUILT_IN = "/usr/local/share/ncompute/triton"
DRIVER = "cuda_utils" + sysconfig.get_config_var("EXT_SUFFIX")


class Cache(FileCacheManager):
    def get_file(self, filename: str) -> str | None:
        # By name: its key names the folder of the graphics driver, which every computer has elsewhere.
        path = os.path.join(BUILT_IN, filename)
        return path if filename == DRIVER and os.path.exists(path) else super().get_file(filename)


def build() -> None:
    """Compile the driver as Triton does, where there is a C compiler."""
    from triton.backends.nvidia import driver

    os.makedirs(BUILT_IN, exist_ok=True)
    with tempfile.TemporaryDirectory() as d:
        # The graphics driver's library comes from the computer when a job runs. To link, an empty
        # one of that name is enough, if the linker is told to keep what it finds no use for.
        library = os.path.join(d, "libcuda.so.1")
        subprocess.run(["gcc", "-shared", "-Wl,-soname,libcuda.so.1", "-o", library, "-x", "c", "/dev/null"], check=True)
        include = [f"-I{i}" for i in (*driver.include_dirs, sysconfig.get_paths()["include"])]
        subprocess.run(["gcc", os.path.join(driver.dirname, "driver.c"), "-O3", "-shared", "-fPIC", "-Wno-psabi", *include,
                        "-Wl,--no-as-needed", f"-L{d}", "-l:libcuda.so.1", "-o", os.path.join(BUILT_IN, DRIVER)], check=True)
    needs = subprocess.run(["readelf", "-d", os.path.join(BUILT_IN, DRIVER)], check=True, capture_output=True, text=True).stdout
    if "[libcuda.so.1]" not in needs:  # it would fail to load in every job
        raise SystemExit("Triton's driver was built without the graphics driver's library")


if __name__ == "__main__":
    build()
