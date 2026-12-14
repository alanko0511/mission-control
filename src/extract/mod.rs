//! Text extraction: turns an original file into Markdown.
//!
//! [`Extractor`] is the seam. [`LocalExtractor`] is the real implementation
//! (anydoc for documents with a text layer, OCR for scans and images); tests
//! use their own fakes. Everything here runs locally: nothing is sent over
//! the network.

mod email;
mod local;
pub mod ocr;
mod pdf;
#[cfg(test)]
#[path = "../../tests/common/pdf.rs"]
mod test_pdf;

use std::path::Path;

pub use local::LocalExtractor;

/// How the Markdown of a document was obtained (`documents.extraction_method`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Anydoc,
    Ocr,
    /// Parsed as an email message (headers and text body).
    Email,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Anydoc => "anydoc",
            Method::Ocr => "ocr",
            Method::Email => "email",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    pub markdown: String,
    pub method: Method,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtractError {
    /// The file type cannot be extracted (`extraction_status = 'unsupported'`).
    #[error("unsupported file type: {0}")]
    Unsupported(String),
    /// Extraction was attempted and failed (`extraction_status = 'failed'`).
    #[error("{0}")]
    Failed(String),
}

/// Extracts Markdown from a file. Implementations are CPU-bound and
/// blocking: call them from `tokio::task::spawn_blocking`.
pub trait Extractor: Send + Sync {
    fn extract(&self, bytes: &[u8], kind: FileKind) -> Result<Extracted, ExtractError>;
}

/// File type, detected from the content first and the file name second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A format anydoc converts (PDF, office documents, CSV, ...).
    Document(anydoc::Format),
    /// A raster image that goes straight to OCR.
    Image(ImageKind),
    /// An email message (RFC 5322, `.eml`).
    Email,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Jpeg,
    Png,
    Tiff,
}

impl ImageKind {
    fn format(self) -> image::ImageFormat {
        match self {
            ImageKind::Jpeg => image::ImageFormat::Jpeg,
            ImageKind::Png => image::ImageFormat::Png,
            ImageKind::Tiff => image::ImageFormat::Tiff,
        }
    }
}

impl FileKind {
    /// Detect the type of `bytes`. Magic bytes win; the extension of
    /// `filename` is the fallback (needed for CSV, which has no signature).
    pub fn detect(bytes: &[u8], filename: &str) -> FileKind {
        match image::guess_format(bytes) {
            Ok(image::ImageFormat::Jpeg) => return FileKind::Image(ImageKind::Jpeg),
            Ok(image::ImageFormat::Png) => return FileKind::Image(ImageKind::Png),
            Ok(image::ImageFormat::Tiff) => return FileKind::Image(ImageKind::Tiff),
            _ => {}
        }
        if let Some(format) = anydoc::Format::from_bytes(bytes) {
            return FileKind::Document(format);
        }
        let extension = Path::new(filename).extension().and_then(|ext| ext.to_str());
        if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("eml"))
            || email::looks_like_email(bytes)
        {
            return FileKind::Email;
        }
        match extension.and_then(anydoc::Format::from_extension) {
            Some(format) => FileKind::Document(format),
            None => FileKind::Unknown,
        }
    }

    /// MIME type stored in `documents.mime` and sent when serving the original.
    pub fn mime(self, filename: &str) -> &'static str {
        use anydoc::Format;
        match self {
            FileKind::Image(ImageKind::Jpeg) => "image/jpeg",
            FileKind::Image(ImageKind::Png) => "image/png",
            FileKind::Image(ImageKind::Tiff) => "image/tiff",
            FileKind::Document(format) => match format {
                Format::Pdf => "application/pdf",
                Format::Doc => "application/msword",
                Format::Docx => {
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                }
                Format::Odt => "application/vnd.oasis.opendocument.text",
                Format::Ppt => "application/vnd.ms-powerpoint",
                Format::Pptx => {
                    "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                }
                Format::Odp => "application/vnd.oasis.opendocument.presentation",
                Format::Rtf => "application/rtf",
                Format::Epub => "application/epub+zip",
                Format::Excel if filename.to_ascii_lowercase().ends_with(".xls") => {
                    "application/vnd.ms-excel"
                }
                Format::Excel => {
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                }
                Format::Ods => "application/vnd.oasis.opendocument.spreadsheet",
                Format::Csv => "text/csv",
            },
            FileKind::Email => "message/rfc822",
            FileKind::Unknown => "application/octet-stream",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    #[test]
    fn detects_by_magic_bytes_before_extension() {
        assert_eq!(
            FileKind::detect(b"%PDF-1.7\n...", "scan.jpg"),
            FileKind::Document(anydoc::Format::Pdf)
        );
        assert_eq!(
            FileKind::detect(PNG, "receipt.pdf"),
            FileKind::Image(ImageKind::Png)
        );
        assert_eq!(
            FileKind::detect(b"\xff\xd8\xff\xe0", "x"),
            FileKind::Image(ImageKind::Jpeg)
        );
        assert_eq!(
            FileKind::detect(b"II*\0", "x"),
            FileKind::Image(ImageKind::Tiff)
        );
    }

    #[test]
    fn falls_back_to_extension() {
        assert_eq!(
            FileKind::detect(b"date,amount\n2026-01-01,5\n", "export.CSV"),
            FileKind::Document(anydoc::Format::Csv)
        );
        assert_eq!(FileKind::detect(b"hello", "notes.txt"), FileKind::Unknown);
        assert_eq!(
            FileKind::detect(b"hello", "no-extension"),
            FileKind::Unknown
        );
    }

    #[test]
    fn mime_types() {
        let pdf = FileKind::Document(anydoc::Format::Pdf);
        assert_eq!(pdf.mime("a.pdf"), "application/pdf");
        let excel = FileKind::Document(anydoc::Format::Excel);
        assert_eq!(excel.mime("old.XLS"), "application/vnd.ms-excel");
        assert!(excel.mime("new.xlsx").contains("spreadsheetml"));
        assert_eq!(FileKind::Unknown.mime("x"), "application/octet-stream");
        assert_eq!(FileKind::Image(ImageKind::Tiff).mime("x"), "image/tiff");
        assert_eq!(FileKind::Email.mime("x.eml"), "message/rfc822");
    }

    #[test]
    fn email_is_sniffed_from_its_header_block() {
        let crlf = b"Received: from mx.example.com by mail.example.com\r\n\
            From: Alex Example <alex@example.com>\r\n\
            To: sam@example.com\r\n\
            Subject: Your invoice\r\n\
            \tcontinued on a folded line\r\n\
            Date: Sat, 31 Jan 2026 10:00:00 +0000\r\n\
            Message-ID: <1@example.com>\r\n\
            \r\n\
            Hello\r\n";
        let lf = b"MIME-Version: 1.0\nFrom: alex@example.com\nSubject: hi\n\nbody\n";
        let headers_only = b"From: alex@example.com\nDate: Sat, 31 Jan 2026 10:00:00 +0000\n\n";
        for (bytes, name) in [
            (&crlf[..], "upload"),
            (&lf[..], "mail.txt"),
            (&headers_only[..], "noext"),
        ] {
            assert_eq!(FileKind::detect(bytes, name), FileKind::Email, "{name}");
        }
    }

    #[test]
    fn other_files_are_not_mistaken_for_email() {
        let cases: [(&[u8], &str); 8] = [
            // Magic bytes win, even with an .eml name.
            (b"%PDF-1.7\nFrom: alex@example.com\nSubject: x\n\n", "x.eml"),
            (PNG, "x.eml"),
            // A note with a header-like first line.
            (b"Subject: shopping\n\neggs, milk\n", "notes.txt"),
            // Header-like lines that are not mail headers.
            (b"Note: call back\nTodo: pay bill\n\nmore\n", "todo.txt"),
            // No blank line ending the block.
            (
                b"From: alex@example.com\nSubject: x\nbody without a blank line",
                "x",
            ),
            // Text before the headers.
            (b"Hello\nFrom: alex@example.com\nSubject: x\n\n", "x"),
            (b"date,amount\n2026-01-01,5\n", "export.csv"),
            (b"", "empty"),
        ];
        for (bytes, name) in cases {
            assert_ne!(
                FileKind::detect(bytes, name),
                FileKind::Email,
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn eml_extension_means_email() {
        for name in ["message.eml", "Re: Invoice.EML", "x.Eml"] {
            assert_eq!(
                FileKind::detect(b"whatever", name),
                FileKind::Email,
                "{name}"
            );
        }
    }
}
