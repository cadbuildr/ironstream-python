# ironstream (Python bindings)

PyO3 bindings for the [IronStream](https://github.com/cadbuildr/ironstream) CAD
geometry kernel — a from-scratch, zero-dependency Rust port of OpenCascade.

This is one of three consumption paths off the IronStream kernel (the other two
— native Rust and a WASM/TypeScript export — live elsewhere). It mirrors the
kernel's OCCT-shaped prelude, in the spirit of
[pyOCCT](https://github.com/trelau/pyOCCT): symbols are available both flat and
under OCCT-style submodules.

```python
import ironstream as ist

box = ist.make_box(ist.Pnt(0, 0, 0), 20, 20, 20)
hole = ist.make_cylinder(5, 20)
part = ist.cut(box, hole)
print(part.volume())

with open("part.stl", "wb") as f:
    f.write(ist.write_binary_stl(part.mesh()))
```

pyOCCT-style namespaces are also available:

```python
from ironstream.gp import Pnt
from ironstream.prim import make_box
from ironstream.algo import cut
```

## Layout

| Namespace              | Contents                                                            |
| ---------------------- | ------------------------------------------------------------------- |
| `ironstream.gp`        | `Pnt` (`Vec3`, `Point3`), `Ax1`, `Trsf`                             |
| `ironstream.topods`    | `Vertex`, `Wire`, `Face`, `Solid`, `Compound`                       |
| `ironstream.mesh`      | `TriMesh`, `BBox`                                                    |
| `ironstream.prim`      | `make_box/cylinder/cone/sphere/torus/prism/revol`, `MeshParams`     |
| `ironstream.builder`   | `make_polygon`, `make_face`, `make_face_with_holes`, `transform`    |
| `ironstream.algo`      | `fuse`, `cut`, `common`, `fuse_all`                                  |
| `ironstream.io`        | `write_binary_stl`, `write_ascii_stl`, `write_step`                 |

## Compiling a cadbuildr DAG

`compile_dag` runs the kernel's `ironstream-dag` walker on a cadbuildr
compiler-input DAG (the JSON that `foundation`/castiron produce) and returns one
solid per part:

```python
import ironstream as ist

r = ist.compile_dag(dag_json)              # optional: compile_dag(dag_json, ist.MeshParams(...))
for p in r["parts"]:                      # {"name", "node_id", "solid": ist.Solid}
    print(p["name"], p["solid"].volume())
print(r["errors"], r["unsupported"])      # per-node errors, operation types not built
```

## Sessions: build again and again, with a geometry cache

`Session` is the kernel's DAG session (`ironstream_dag::session`). It builds a
DAG to part meshes in the parts' own coordinates plus one placement per part,
and keeps what it built: in memory for the next build, on disk for the next
process. Identical parts are built once, a part that only moved is not
rebuilt, an edit rebuilds the part it touches.

```python
import ironstream as ist

session = ist.Session(cache_dir="~/.cache/cadbuildr/geometry")   # None: memory only
build = session.build(dag_json)            # str or bytes
build.instances     # [{"node_id", "name", "mesh", "transform"}, ...] (4x4, column-major)
build.mesh(0)       # {"key", "volume", "vertices", "triangles", "positions", "indices"}, local coordinates
build.stl()         # bytes, world coordinates
build.stats         # parts_built, parts_cached, parts_from_disk, ops_built, ..., timings in µs
build.errors, build.unsupported
```

A producer in the same interpreter does not have to write JSON. `build` also
takes any object with `__fdn_dag__()`: a `PyCapsule` named
`cadbuildr.foundation.dag.v1` around a "DAG handle, version 1" (specified by
CADbuildr Foundation). The kernel reads the producer's nodes through it;
`build.source` says `"handle"`. With an `identity` (a string that changes
whenever the DAG does) the build is stored under it, and `lookup` answers it
later without reading the DAG at all:

```python
handle = dag_handle(model)                              # cadbuildr.foundation.handoff
build = session.lookup(handle.identity) or session.build(handle, identity=handle.identity)
```

`castiron.build(model)` does exactly this.

A session can be used from any thread; its builds run one at a time, without
the GIL. A build with errors is not cached: the next build of that DAG reports
them again. A cache directory that cannot be opened or written never fails a
build: the session goes on in memory and `session.cache_error` says why.
`Session` is not part of the Pyodide wheel.

## Development

Requires a Rust toolchain and [maturin](https://www.maturin.rs/). The kernel is
pulled in as a local path dependency (`../ironstream`), so clone both repos as
siblings.

```bash
uv venv
maturin develop            # builds the kernel + binding, installs into the venv
python -c "import ironstream; print(ironstream.make_box(ironstream.Pnt(0,0,0),1,1,1).volume())"
```

Build a distributable wheel with `maturin build --release`.

## Releasing

Install from PyPI with `pip install cadbuildr-ironstream` (imported as `import ironstream`).
To release: bump `version` in both `pyproject.toml` and `Cargo.toml` (and `KERNEL_REF`
in `.github/workflows/publish-pypi.yml` to the kernel commit you built against),
then push a `vX.Y.Z` tag. The workflow builds Linux (x86_64, aarch64), macOS (arm64,
x86_64) and Windows wheels plus an sdist and publishes them via PyPI Trusted Publishing.

## Pyodide / WebAssembly

The binding also builds as a **Pyodide wheel** (~140 KB) that runs the whole
kernel in the browser — this powers the live demo on the IronStream project
page:

```bash
chmod +x scripts/build_pyodide_wheel.sh
./scripts/build_pyodide_wheel.sh    # -> dist/cadbuildr_ironstream-*-emscripten_*_wasm32.whl
```

The script pins the full toolchain (pyodide xbuildenv 0.29.4, emscripten 4.0.9,
rust nightly-2025-02-01 + pyodide's wasm-eh sysroot) and documents why each pin
exists. Load it in a page with:

```js
const { loadPyodide } = await import("https://cdn.jsdelivr.net/pyodide/v0.29.4/full/pyodide.mjs");
const py = await loadPyodide({ indexURL: "https://cdn.jsdelivr.net/pyodide/v0.29.4/full/" });
await py.loadPackage("<url of the .whl>");
py.runPython(`import ironstream as ist; print(ist.make_sphere(10).volume())`);
```
