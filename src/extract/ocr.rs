//! Local OCR with oar-ocr (PaddleOCR models on ONNX Runtime).
//!
//! Nothing is loaded at startup. The first page that needs OCR loads the
//! ONNX Runtime library and the models; if either is missing, that page (and
//! every later one) fails with a clear error while the rest of the program
//! keeps working.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::OnceLock;

use image::RgbImage;
use oar_ocr::oarocr::{OAROCR, OAROCRBuilder};

/// Recognizes the text on one page image.
pub trait Ocr: Send + Sync {
    fn recognize(&self, page: RgbImage) -> Result<String, OcrError>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OcrError {
    #[error("OCR models not configured (set OCR_MODELS_DIR)")]
    NotConfigured,
    #[error("OCR is unavailable: {0}")]
    Unavailable(String),
    #[error("OCR failed: {0}")]
    Failed(String),
}

/// Recognition language: selects the recognition model and dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrLanguage {
    /// English (PP-OCRv5 English recognizer).
    #[default]
    English,
    /// Latin-script languages (PP-OCRv5 Latin recognizer).
    Latin,
}

impl FromStr for OcrLanguage {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "en" | "english" => Ok(OcrLanguage::English),
            "latin" => Ok(OcrLanguage::Latin),
            other => Err(format!(
                "unknown OCR language {other:?}; expected en or latin"
            )),
        }
    }
}

/// Model file names inside `OCR_MODELS_DIR`. They match the names in
/// oar-ocr's model registry, so the files can be fetched under these names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    pub detection: PathBuf,
    pub recognition: PathBuf,
    pub dictionary: PathBuf,
}

impl ModelFiles {
    pub fn in_dir(dir: &Path, language: OcrLanguage) -> Self {
        let (recognition, dictionary) = match language {
            OcrLanguage::English => ("en_pp-ocrv5_mobile_rec.onnx", "ppocrv5_en_dict.txt"),
            OcrLanguage::Latin => ("latin_pp-ocrv5_mobile_rec.onnx", "ppocrv5_latin_dict.txt"),
        };
        Self {
            detection: dir.join("pp-ocrv5_mobile_det.onnx"),
            recognition: dir.join(recognition),
            dictionary: dir.join(dictionary),
        }
    }

    fn missing(&self) -> Vec<&Path> {
        [&self.detection, &self.recognition, &self.dictionary]
            .into_iter()
            .map(PathBuf::as_path)
            .filter(|path| !path.is_file())
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OcrConfig {
    /// Directory with the model files (`OCR_MODELS_DIR`); `None` disables OCR.
    pub models_dir: Option<PathBuf>,
    pub language: OcrLanguage,
    /// ONNX Runtime shared library (`ORT_DYLIB_PATH`). `None` means the
    /// platform's default name (`libonnxruntime.so`) on the library path.
    pub ort_dylib: Option<PathBuf>,
}

/// oar-ocr behind [`Ocr`], initialized on first use.
pub struct OarOcr {
    config: OcrConfig,
    engine: OnceLock<Result<OAROCR, OcrError>>,
}

impl OarOcr {
    pub fn new(config: OcrConfig) -> Self {
        Self {
            config,
            engine: OnceLock::new(),
        }
    }

    fn engine(&self) -> Result<&OAROCR, OcrError> {
        self.engine
            .get_or_init(|| load(&self.config))
            .as_ref()
            .map_err(Clone::clone)
    }
}

fn load(config: &OcrConfig) -> Result<OAROCR, OcrError> {
    let dir = config
        .models_dir
        .as_deref()
        .ok_or(OcrError::NotConfigured)?;
    let files = ModelFiles::in_dir(dir, config.language);
    let missing = files.missing();
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().map(|p| p.display().to_string()).collect();
        return Err(OcrError::Unavailable(format!(
            "model files not found: {}",
            list.join(", ")
        )));
    }

    // Load ONNX Runtime explicitly so a missing library is an error rather
    // than the panic `ort` raises when it loads the library lazily.
    let dylib = config.ort_dylib.clone().unwrap_or_else(|| {
        PathBuf::from(format!(
            "{}onnxruntime{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        ))
    });
    ort::init_from(&dylib).map_err(|e| {
        OcrError::Unavailable(format!(
            "cannot load ONNX Runtime (set ORT_DYLIB_PATH): {e}"
        ))
    })?;

    tracing::info!(models = %dir.display(), language = ?config.language, "loading OCR models");
    OAROCRBuilder::new(files.detection, files.recognition, files.dictionary)
        .build()
        .map_err(|e| OcrError::Unavailable(format!("cannot load OCR models: {e}")))
}

impl Ocr for OarOcr {
    fn recognize(&self, page: RgbImage) -> Result<String, OcrError> {
        let engine = self.engine()?;
        let mut pages = engine
            .predict_with_rows(vec![page])
            .map_err(|e| OcrError::Failed(e.to_string()))?;
        let Some(page) = pages.pop() else {
            return Ok(String::new());
        };
        page.page
            .text_by_rows(&page.row_ids)
            .map_err(|e| OcrError::Failed(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_parse() {
        assert_eq!("en".parse(), Ok(OcrLanguage::English));
        assert_eq!(" Latin ".parse(), Ok(OcrLanguage::Latin));
        assert!("klingon".parse::<OcrLanguage>().is_err());
    }

    #[test]
    fn model_files_follow_registry_names() {
        let files = ModelFiles::in_dir(Path::new("/models"), OcrLanguage::English);
        assert_eq!(
            files.detection,
            PathBuf::from("/models/pp-ocrv5_mobile_det.onnx")
        );
        assert_eq!(
            files.recognition,
            PathBuf::from("/models/en_pp-ocrv5_mobile_rec.onnx")
        );
        assert_eq!(
            files.dictionary,
            PathBuf::from("/models/ppocrv5_en_dict.txt")
        );
    }

    #[test]
    fn unconfigured_ocr_reports_it_only_when_used() {
        let ocr = OarOcr::new(OcrConfig::default());
        assert_eq!(
            ocr.recognize(RgbImage::new(4, 4)),
            Err(OcrError::NotConfigured)
        );
        assert_eq!(
            OcrError::NotConfigured.to_string(),
            "OCR models not configured (set OCR_MODELS_DIR)"
        );
    }

    #[test]
    fn missing_model_files_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let ocr = OarOcr::new(OcrConfig {
            models_dir: Some(dir.path().to_owned()),
            ..OcrConfig::default()
        });
        match ocr.recognize(RgbImage::new(4, 4)) {
            Err(OcrError::Unavailable(message)) => {
                assert!(message.contains("pp-ocrv5_mobile_det.onnx"), "{message}");
                assert!(message.contains("ppocrv5_en_dict.txt"), "{message}");
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    /// The OCR assets the Docker image bundles, for real: run with
    /// `OCR_MODELS_DIR=... ORT_DYLIB_PATH=... cargo test --lib -- --ignored real_ocr`.
    #[test]
    #[ignore = "needs ONNX Runtime and the OCR models (OCR_MODELS_DIR, ORT_DYLIB_PATH)"]
    fn real_ocr_reads_a_rendered_page() {
        let ocr = OarOcr::new(OcrConfig {
            models_dir: std::env::var_os("OCR_MODELS_DIR").map(PathBuf::from),
            language: OcrLanguage::English,
            ort_dylib: std::env::var_os("ORT_DYLIB_PATH").map(PathBuf::from),
        });
        let pdf = crate::extract::test_pdf::with_pages(&[crate::extract::test_pdf::Page::Text(
            "Invoice total 42.50",
        )]);
        let mut text = String::new();
        crate::extract::pdf::for_each_page(&pdf, |_, page| {
            text = ocr.recognize(page)?;
            Ok::<_, OcrError>(())
        })
        .unwrap()
        .unwrap();
        assert!(text.contains("Invoice total 42.50"), "{text:?}");
    }
}
