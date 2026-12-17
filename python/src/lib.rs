#![allow(clippy::too_many_arguments)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyAny;
use rayon::prelude::*;

use ::markitdown_nano::{
    ConvertOptions, DocumentConverterResult as RustResult, MarkItDown as RustMarkItDown, StreamInfo,
};

/// Result object matching `microsoft/markitdown`'s `DocumentConverterResult`.
#[pyclass(name = "DocumentConverterResult", frozen)]
#[derive(Clone)]
struct PyDocumentConverterResult {
    #[pyo3(get)]
    markdown: String,
    #[pyo3(get)]
    title: Option<String>,
}

#[pymethods]
impl PyDocumentConverterResult {
    /// Upstream alias for `.markdown`.
    #[getter]
    fn text_content(&self) -> &str {
        &self.markdown
    }

    fn __str__(&self) -> &str {
        &self.markdown
    }

    fn __repr__(&self) -> String {
        format!(
            "DocumentConverterResult(title={:?}, len={})",
            self.title,
            self.markdown.len()
        )
    }
}

impl From<RustResult> for PyDocumentConverterResult {
    fn from(r: RustResult) -> Self {
        Self {
            markdown: r.markdown,
            title: r.title,
        }
    }
}

/// Drop-in Rust-backed replacement for `markitdown.MarkItDown`, releasing the Python GIL
/// during conversion and providing multi-core `convert_batch`.
#[pyclass(name = "MarkItDown")]
struct PyMarkItDown {
    keep_data_uris: bool,
}

impl PyMarkItDown {
    fn engine(&self, keep_data_uris: Option<bool>) -> RustMarkItDown {
        RustMarkItDown::with_options(ConvertOptions {
            keep_data_uris: keep_data_uris.unwrap_or(self.keep_data_uris),
            ..Default::default()
        })
    }

    fn make_info(
        file_extension: Option<String>,
        mimetype: Option<String>,
        charset: Option<String>,
        url: Option<String>,
    ) -> StreamInfo {
        StreamInfo {
            extension: file_extension,
            mimetype,
            charset,
            url,
            ..Default::default()
        }
    }
}

#[pymethods]
impl PyMarkItDown {
    #[new]
    #[pyo3(signature = (keep_data_uris = false))]
    fn new(keep_data_uris: bool) -> Self {
        Self { keep_data_uris }
    }

    /// Convert a file path (`str`/`os.PathLike`), `file:`/`data:` URI, `bytes`, or binary file-like object.
    #[pyo3(signature = (source, *, file_extension = None, mimetype = None, charset = None, url = None, keep_data_uris = None))]
    fn convert(
        &self,
        py: Python<'_>,
        source: &Bound<'_, PyAny>,
        file_extension: Option<String>,
        mimetype: Option<String>,
        charset: Option<String>,
        url: Option<String>,
        keep_data_uris: Option<bool>,
    ) -> PyResult<PyDocumentConverterResult> {
        // 1. bytes / bytearray
        if let Ok(buf) = source.extract::<Vec<u8>>() {
            return self.convert_bytes(
                py,
                buf,
                file_extension,
                mimetype,
                charset,
                url,
                keep_data_uris,
            );
        }
        // 2. str or os.PathLike (__fspath__)
        if let Ok(s) = source.extract::<String>() {
            if s.starts_with("data:") || s.starts_with("file:") {
                return self.convert_uri(
                    py,
                    s,
                    file_extension,
                    mimetype,
                    charset,
                    url,
                    keep_data_uris,
                );
            }
            return self.convert_local(
                py,
                s,
                file_extension,
                mimetype,
                charset,
                url,
                keep_data_uris,
            );
        }
        if source.hasattr("__fspath__")? {
            let fspath: String = source.call_method0("__fspath__")?.extract()?;
            return self.convert_local(
                py,
                fspath,
                file_extension,
                mimetype,
                charset,
                url,
                keep_data_uris,
            );
        }
        // 3. Binary file-like stream with .read()
        if source.hasattr("read")? {
            let data: Vec<u8> = source.call_method0("read")?.extract()?;
            return self.convert_bytes(
                py,
                data,
                file_extension,
                mimetype,
                charset,
                url,
                keep_data_uris,
            );
        }
        Err(PyRuntimeError::new_err(
            "Unsupported source type: expected str, PathLike, bytes, or binary stream with .read()",
        ))
    }

    #[pyo3(signature = (path, *, file_extension = None, mimetype = None, charset = None, url = None, keep_data_uris = None))]
    fn convert_local(
        &self,
        py: Python<'_>,
        path: String,
        file_extension: Option<String>,
        mimetype: Option<String>,
        charset: Option<String>,
        url: Option<String>,
        keep_data_uris: Option<bool>,
    ) -> PyResult<PyDocumentConverterResult> {
        let engine = self.engine(keep_data_uris);
        let info = Self::make_info(file_extension, mimetype, charset, url);
        let res = py.allow_threads(move || engine.convert_path(&path, Some(info)));
        res.map(Into::into)
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    #[pyo3(signature = (uri, *, file_extension = None, mimetype = None, charset = None, url = None, keep_data_uris = None))]
    fn convert_uri(
        &self,
        py: Python<'_>,
        uri: String,
        file_extension: Option<String>,
        mimetype: Option<String>,
        charset: Option<String>,
        url: Option<String>,
        keep_data_uris: Option<bool>,
    ) -> PyResult<PyDocumentConverterResult> {
        let engine = self.engine(keep_data_uris);
        let info = Self::make_info(file_extension, mimetype, charset, url);
        let res = py.allow_threads(move || engine.convert_uri(&uri, Some(info)));
        res.map(Into::into)
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    #[pyo3(signature = (stream, *, file_extension = None, mimetype = None, charset = None, url = None, keep_data_uris = None))]
    fn convert_stream(
        &self,
        py: Python<'_>,
        stream: &Bound<'_, PyAny>,
        file_extension: Option<String>,
        mimetype: Option<String>,
        charset: Option<String>,
        url: Option<String>,
        keep_data_uris: Option<bool>,
    ) -> PyResult<PyDocumentConverterResult> {
        let data: Vec<u8> = stream.call_method0("read")?.extract()?;
        self.convert_bytes(
            py,
            data,
            file_extension,
            mimetype,
            charset,
            url,
            keep_data_uris,
        )
    }

    #[pyo3(signature = (data, *, file_extension = None, mimetype = None, charset = None, url = None, keep_data_uris = None))]
    fn convert_bytes(
        &self,
        py: Python<'_>,
        data: Vec<u8>,
        file_extension: Option<String>,
        mimetype: Option<String>,
        charset: Option<String>,
        url: Option<String>,
        keep_data_uris: Option<bool>,
    ) -> PyResult<PyDocumentConverterResult> {
        let engine = self.engine(keep_data_uris);
        let info = Self::make_info(file_extension, mimetype, charset, url);
        let res = py.allow_threads(move || engine.convert_bytes(&data, info));
        res.map(Into::into)
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    /// Convert a list of file paths in parallel across all CPU cores (GIL released via Rayon).
    #[pyo3(signature = (paths, *, keep_data_uris = None))]
    fn convert_batch(
        &self,
        py: Python<'_>,
        paths: Vec<String>,
        keep_data_uris: Option<bool>,
    ) -> PyResult<Vec<PyDocumentConverterResult>> {
        let engine = self.engine(keep_data_uris);
        let results: Vec<Result<RustResult, String>> = py.allow_threads(move || {
            paths
                .par_iter()
                .map(|p| {
                    engine
                        .convert_path(p, None)
                        .map_err(|e| format!("{p}: {e}"))
                })
                .collect()
        });
        let mut out = Vec::with_capacity(results.len());
        for r in results {
            out.push(r.map(Into::into).map_err(PyRuntimeError::new_err)?);
        }
        Ok(out)
    }
}

#[pymodule]
fn markitdown_nano(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyMarkItDown>()?;
    m.add_class::<PyDocumentConverterResult>()?;
    Ok(())
}
