//! `ironstream.Session`: the kernel's DAG session (`ironstream_dag::session`).
//!
//! A session builds a CADbuildr DAG to part meshes in the parts' own
//! coordinates plus one placement per part, and keeps what it built: in
//! memory for the next build, on disk for the next process.
//!
//! The DAG comes in as JSON text, or, from a producer in this process, as an
//! object with `__fdn_dag__()`: a capsule around a Foundation DAG handle,
//! read without any text in between (`ironstream_dag::handle`).

use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use ironstream_dag::dag::CompilerInputDag;
use ironstream_dag::handle::{self, FdnDag};
use ironstream_dag::session::{hex, Build, Options, Session, KERNEL_FINGERPRINT};
use pyo3::exceptions::{PyIndexError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyCapsule, PyDict, PyList, PyString};

/// How a DAG reached the kernel.
#[derive(Clone, Copy)]
enum Source {
    Json,
    Handle,
    /// Not at all: the build was answered from its identity.
    Identity,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Json => "json",
            Source::Handle => "handle",
            Source::Identity => "identity",
        }
    }
}

fn read(dag: &Bound<'_, PyAny>) -> PyResult<(CompilerInputDag, Source)> {
    if let Ok(text) = dag.downcast::<PyString>() {
        let input = CompilerInputDag::from_json(&text.to_cow()?).map_err(PyValueError::new_err)?;
        return Ok((input, Source::Json));
    }
    if let Ok(bytes) = dag.downcast::<PyBytes>() {
        let text = std::str::from_utf8(bytes.as_bytes())
            .map_err(|_| PyValueError::new_err("the DAG bytes are not UTF-8 JSON"))?;
        let input = CompilerInputDag::from_json(text).map_err(PyValueError::new_err)?;
        return Ok((input, Source::Json));
    }
    if dag.hasattr("__fdn_dag__")? {
        let capsule = dag.call_method0("__fdn_dag__")?;
        let capsule = capsule
            .downcast::<PyCapsule>()
            .map_err(|_| PyTypeError::new_err("__fdn_dag__() did not return a capsule"))?;
        let expected = CStr::from_bytes_with_nul(handle::CAPSULE_NAME).expect("a C string");
        if capsule.name()? != Some(expected) {
            return Err(PyTypeError::new_err(format!(
                "__fdn_dag__() returned a capsule that is not {expected:?}"
            )));
        }
        // SAFETY: a capsule of this name holds an `FdnDag` (the producer's
        // contract), alive as long as `capsule`; the GIL is held.
        let input = unsafe { handle::read(capsule.pointer() as *const FdnDag) }
            .map_err(PyValueError::new_err)?;
        return Ok((input, Source::Handle));
    }
    Err(PyTypeError::new_err(
        "a DAG is JSON text (str or bytes) or an object with __fdn_dag__()",
    ))
}

/// A kernel and its geometry cache. Keep one per process: what one build made
/// is reused by the next. Any thread may use it; builds run one at a time.
#[pyclass(name = "Session", module = "ironstream", frozen)]
pub struct PySession {
    inner: Mutex<Session>,
}

impl PySession {
    /// The session, once no other thread is in it. Taken without the GIL
    /// only, so a thread that waits here never holds up the one it waits for.
    fn session(&self) -> MutexGuard<'_, Session> {
        // A kernel panic is caught inside the session, which then starts
        // clean: a poisoned lock holds a usable session.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[pymethods]
impl PySession {
    /// `cache_dir`: directory of the on-disk geometry cache, `None` for memory
    /// only. `tolerance` / `angular_tolerance`: linear deflection and angular
    /// tolerance (radians) of the tessellation.
    #[new]
    #[pyo3(signature = (cache_dir=None, max_cache_bytes=0, tolerance=None, angular_tolerance=None))]
    fn new(
        cache_dir: Option<PathBuf>,
        max_cache_bytes: u64,
        tolerance: Option<f64>,
        angular_tolerance: Option<f64>,
    ) -> PyResult<Self> {
        let tolerances = match (tolerance, angular_tolerance) {
            (None, None) => None,
            (t, a) => Some((t.unwrap_or(0.0), a.unwrap_or(0.0))),
        };
        let options = Options {
            cache_dir,
            max_cache_bytes,
            tolerances,
        };
        Ok(Self {
            inner: Mutex::new(Session::new(options).map_err(PyRuntimeError::new_err)?),
        })
    }

    /// Build a DAG: JSON text, or an object with `__fdn_dag__()`.
    ///
    /// `identity`: a string that changes whenever the DAG does (the caller's
    /// word; Foundation gives one with its DAG handle). The build is stored
    /// under it, so `lookup(identity)` answers it later without the DAG.
    /// Without one the DAG is identified by its content.
    #[pyo3(signature = (dag, identity=None))]
    fn build(
        &self,
        py: Python<'_>,
        dag: &Bound<'_, PyAny>,
        identity: Option<&str>,
    ) -> PyResult<PyBuild> {
        let started = Instant::now();
        let (input, source) = read(dag)?;
        let read_us = started.elapsed().as_micros() as u64;
        let build = py
            .allow_threads(|| self.session().build(&input, identity))
            .map_err(PyRuntimeError::new_err)?;
        Ok(PyBuild {
            build,
            source,
            read_us,
        })
    }

    /// The build stored under `identity` by this session or an earlier
    /// process, or `None`. No DAG is needed and the kernel is not called.
    fn lookup(&self, py: Python<'_>, identity: &str) -> Option<PyBuild> {
        py.allow_threads(|| self.session().lookup(identity))
            .map(|build| PyBuild {
                build,
                source: Source::Identity,
                read_us: 0,
            })
    }

    /// AP214 STEP text of a DAG. Always built from scratch: cached parts are
    /// meshes and have no exact faces.
    #[pyo3(signature = (dag, name="model"))]
    fn step(&self, py: Python<'_>, dag: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
        let (input, _) = read(dag)?;
        py.allow_threads(|| self.session().step(&input, name))
            .map_err(PyRuntimeError::new_err)
    }

    /// Forget what is held in memory (the disk cache stays).
    fn clear(&self, py: Python<'_>) {
        py.allow_threads(|| self.session().clear());
    }

    /// The cache namespace: one per kernel build and tessellation setting.
    #[getter]
    fn namespace(&self, py: Python<'_>) -> String {
        py.allow_threads(|| self.session().namespace().to_string())
    }

    /// Why the cache is in memory only although `cache_dir` was given (the
    /// directory could not be opened, or a write to it failed), else `None`.
    /// A cache that cannot be written never fails a build.
    #[getter]
    fn cache_error(&self, py: Python<'_>) -> Option<String> {
        py.allow_threads(|| self.session().cache_error().map(str::to_string))
    }
}

/// What a build made: distinct part meshes in local coordinates, and one
/// placement per part.
#[pyclass(name = "Build", module = "ironstream", frozen)]
pub struct PyBuild {
    build: Build,
    source: Source,
    read_us: u64,
}

#[pymethods]
impl PyBuild {
    /// Kernel errors: a feature that failed is skipped and reported here.
    #[getter]
    fn errors(&self) -> Vec<String> {
        self.build.errors.clone()
    }

    /// Node types the kernel does not handle.
    #[getter]
    fn unsupported(&self) -> Vec<String> {
        self.build.unsupported.clone()
    }

    /// How the DAG reached the kernel: `"json"`, `"handle"`, or `"identity"`
    /// when the build was answered without it.
    #[getter]
    fn source(&self) -> &'static str {
        self.source.name()
    }

    #[getter]
    fn mesh_count(&self) -> usize {
        self.build.meshes.len()
    }

    /// Sum of the part volumes.
    #[getter]
    fn volume(&self) -> f64 {
        self.build.volume()
    }

    #[getter]
    fn triangles(&self) -> usize {
        self.build.triangles()
    }

    /// One dict per part: `node_id`, `name`, `mesh` (index of its mesh) and
    /// `transform` (part-local → world, column-major 4×4).
    #[getter]
    fn instances<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        for i in &self.build.instances {
            let d = PyDict::new(py);
            d.set_item("node_id", &i.node_id)?;
            d.set_item("name", &i.name)?;
            d.set_item("mesh", i.mesh)?;
            d.set_item("transform", i.transform.to_vec())?;
            out.append(d)?;
        }
        Ok(out)
    }

    /// Mesh `index` in the part's own coordinates: `key` (names the shape in
    /// the cache), `volume`, `positions` (little-endian float32 xyz) and
    /// `indices` (little-endian uint32 triangles).
    fn mesh<'py>(&self, py: Python<'py>, index: usize) -> PyResult<Bound<'py, PyDict>> {
        let m = self
            .build
            .meshes
            .get(index)
            .ok_or_else(|| PyIndexError::new_err("mesh index out of range"))?;
        let d = PyDict::new(py);
        d.set_item("key", hex(&m.key))?;
        d.set_item("volume", m.volume)?;
        d.set_item("vertices", m.verts.len())?;
        d.set_item("triangles", m.tris.len())?;
        d.set_item("positions", PyBytes::new(py, &m.positions_f32()))?;
        d.set_item("indices", PyBytes::new(py, &m.indices_u32()))?;
        Ok(d)
    }

    /// Binary STL of the whole model in world coordinates.
    fn stl<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.build.stl())
    }

    /// Where the work and the time went (times in microseconds).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let s = &self.build.stats;
        let d = PyDict::new(py);
        d.set_item("nodes", s.nodes)?;
        d.set_item("parts", s.parts)?;
        d.set_item("distinct_meshes", s.distinct_meshes)?;
        d.set_item("from_manifest", s.from_manifest)?;
        d.set_item("parts_built", s.parts_built)?;
        d.set_item("parts_instanced", s.parts_instanced)?;
        d.set_item("parts_cached", s.parts_cached)?;
        d.set_item("parts_from_disk", s.parts_from_disk)?;
        d.set_item("ops_built", s.ops_built)?;
        d.set_item("ops_cached", s.ops_cached)?;
        d.set_item("ops_skipped", s.ops_skipped)?;
        d.set_item("read_us", self.read_us)?;
        d.set_item("identity_us", s.identity_us)?;
        d.set_item("compact_us", s.compact_us)?;
        d.set_item("kernel_us", s.kernel_us)?;
        d.set_item("store_us", s.store_us)?;
        d.set_item("total_us", s.total_us)?;
        Ok(d)
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PySession>()?;
    m.add_class::<PyBuild>()?;
    m.add("KERNEL_FINGERPRINT", KERNEL_FINGERPRINT)?;
    m.add("DAG_HANDLE_ABI", handle::ABI)?;
    Ok(())
}
