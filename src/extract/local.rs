//! The real extractor: anydoc first, local OCR as the fallback.

use anydoc::{ConvertError, Format};

use super::ocr::{Ocr, OcrError};
use super::pdf::{self, RenderError};
use super::{ExtractError, Extracted, Extractor, FileKind, ImageKind, Method, email};

/// anydoc (local only: the Rust crate has no network or hosted-OCR code)
/// for files with a text layer. PDFs without usable text (scans) are
/// rendered with hayro and OCR'd page by page; JPEG/PNG/TIFF images are
/// OCR'd directly.
pub struct LocalExtractor {
    ocr: Box<dyn Ocr>,
}

impl LocalExtractor {
    pub fn new(ocr: impl Ocr + 'static) -> Self {
        Self { ocr: Box::new(ocr) }
    }

    fn ocr_image(&self, bytes: &[u8], kind: ImageKind) -> Result<Extracted, ExtractError> {
        // Multi-page TIFFs: the image crate decodes the first page only.
        let image = image::load_from_memory_with_format(bytes, kind.format())
            .map_err(|e| ExtractError::Failed(format!("cannot decode image: {e}")))?
            .to_rgb8();
        let text = self.ocr.recognize(image).map_err(ocr_failed)?;
        Ok(ocr_result(text))
    }

    /// OCR every page, also those that had a text layer: simple, and the
    /// page order and content stay consistent.
    fn ocr_pdf(&self, bytes: &[u8]) -> Result<Extracted, ExtractError> {
        let mut markdown = String::new();
        pdf::for_each_page(bytes, |number, image| {
            let text = self.ocr.recognize(image)?;
            if number > 1 {
                markdown.push('\n');
            }
            markdown.push_str(&format!("<!-- page {number} -->\n\n"));
            if !text.trim().is_empty() {
                markdown.push_str(text.trim_end());
                markdown.push('\n');
            }
            Ok(())
        })
        .map_err(|e| match e {
            RenderError::Encrypted => ExtractError::Failed("the PDF is encrypted".into()),
            RenderError::Invalid => ExtractError::Failed("cannot render the PDF for OCR".into()),
        })?
        .map_err(ocr_failed)?;
        Ok(ocr_result(markdown))
    }
}

fn ocr_failed(e: OcrError) -> ExtractError {
    ExtractError::Failed(e.to_string())
}

fn ocr_result(text: String) -> Extracted {
    Extracted {
        markdown: text,
        method: Method::Ocr,
    }
}

impl Extractor for LocalExtractor {
    fn extract(&self, bytes: &[u8], kind: FileKind) -> Result<Extracted, ExtractError> {
        match kind {
            FileKind::Image(image) => self.ocr_image(bytes, image),
            FileKind::Email => Ok(Extracted {
                markdown: email::to_markdown(bytes)?,
                method: Method::Email,
            }),
            FileKind::Unknown => Err(ExtractError::Unsupported(
                "not a recognized document or image format".into(),
            )),
            FileKind::Document(format) => match anydoc::to_markdown_bytes(bytes, format) {
                Ok(markdown) => Ok(Extracted {
                    markdown,
                    method: Method::Anydoc,
                }),
                // Scanned pages, or (Unsupported) no text layer at all.
                Err(ConvertError::NeedsOcr { .. } | ConvertError::Unsupported(_))
                    if format == Format::Pdf =>
                {
                    self.ocr_pdf(bytes)
                }
                Err(ConvertError::Unsupported(reason)) => Err(ExtractError::Unsupported(reason)),
                Err(ConvertError::Encrypted) => {
                    Err(ExtractError::Failed("the document is encrypted".into()))
                }
                Err(e) => Err(ExtractError::Failed(format!(
                    "anydoc could not convert the document ({}): {e}",
                    e.code()
                ))),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use image::RgbImage;

    use super::*;
    use test_support::pdf::{self as test_pdf, Page};

    /// Returns "page text N" for the Nth call and records image sizes.
    #[derive(Default)]
    struct FakeOcr {
        seen: Mutex<Vec<(u32, u32)>>,
    }

    impl Ocr for &'static FakeOcr {
        fn recognize(&self, page: RgbImage) -> Result<String, OcrError> {
            let mut seen = self.seen.lock().unwrap();
            seen.push(page.dimensions());
            Ok(format!("page text {}", seen.len()))
        }
    }

    struct NoOcr;
    impl Ocr for NoOcr {
        fn recognize(&self, _: RgbImage) -> Result<String, OcrError> {
            Err(OcrError::NotConfigured)
        }
    }

    fn fake() -> &'static FakeOcr {
        Box::leak(Box::default())
    }

    fn extract(
        extractor: &LocalExtractor,
        bytes: &[u8],
        name: &str,
    ) -> Result<Extracted, ExtractError> {
        extractor.extract(bytes, FileKind::detect(bytes, name))
    }

    #[test]
    fn text_pdf_goes_through_anydoc() {
        let ocr = fake();
        let pdf = test_pdf::with_pages(&[Page::Text("Invoice 2026-001 total 42.00")]);
        let out = extract(&LocalExtractor::new(ocr), &pdf, "invoice.pdf").unwrap();
        assert_eq!(out.method, Method::Anydoc);
        assert!(
            out.markdown.contains("Invoice 2026-001 total 42.00"),
            "{}",
            out.markdown
        );
        assert!(ocr.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn scanned_pdf_is_ocrd_page_by_page() {
        let ocr = fake();
        let pdf = test_pdf::with_pages(&[Page::Scan, Page::Text("typed page")]);
        let out = extract(&LocalExtractor::new(ocr), &pdf, "scan.pdf").unwrap();
        assert_eq!(out.method, Method::Ocr);
        assert_eq!(
            out.markdown,
            "<!-- page 1 -->\n\npage text 1\n\n<!-- page 2 -->\n\npage text 2\n"
        );
        assert_eq!(*ocr.seen.lock().unwrap(), [(400, 200), (400, 200)]);
    }

    #[test]
    fn images_are_ocrd_directly() {
        let ocr = fake();
        let mut png = Vec::new();
        RgbImage::new(30, 20)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let out = extract(&LocalExtractor::new(ocr), &png, "receipt.png").unwrap();
        assert_eq!(out, ocr_result("page text 1".into()));
        assert_eq!(*ocr.seen.lock().unwrap(), [(30, 20)]);
    }

    #[test]
    fn csv_is_detected_by_extension() {
        let out = extract(
            &LocalExtractor::new(NoOcr),
            b"date,amount\n2026-01-31,12.50\n",
            "export.csv",
        )
        .unwrap();
        assert_eq!(out.method, Method::Anydoc);
        assert!(out.markdown.contains("12.50"), "{}", out.markdown);
    }

    #[test]
    fn scans_fail_clearly_without_ocr_models() {
        let pdf = test_pdf::with_pages(&[Page::Scan]);
        assert_eq!(
            extract(&LocalExtractor::new(NoOcr), &pdf, "scan.pdf"),
            Err(ExtractError::Failed(
                "OCR models not configured (set OCR_MODELS_DIR)".into()
            ))
        );
    }

    #[test]
    fn unknown_and_broken_files() {
        let extractor = LocalExtractor::new(NoOcr);
        assert!(matches!(
            extract(&extractor, b"plain text", "notes.txt"),
            Err(ExtractError::Unsupported(_))
        ));
        assert!(matches!(
            extract(&extractor, b"%PDF-1.4 truncated", "broken.pdf"),
            Err(ExtractError::Failed(_))
        ));
        assert!(matches!(
            extract(&extractor, b"\x89PNG\r\n\x1a\nbroken", "x.png"),
            Err(ExtractError::Failed(message)) if message.starts_with("cannot decode image")
        ));
    }

    const INVOICE_EML: &str = "From: \"Alex Example\" <alex@example.com>\r\n\
        To: Sam Example <sam@example.com>, billing@example.com\r\n\
        Cc: carol@example.com\r\n\
        Subject: Your invoice\r\n\
        Date: Sat, 31 Jan 2026 10:00:00 +0000\r\n\
        Message-ID: <1@example.com>\r\n\
        Content-Type: text/plain; charset=utf-8\r\n\
        \r\n\
        Your total is 42.50 CAD.\r\n\
        Thanks!\r\n";

    #[test]
    fn email_headers_and_text_body_become_markdown() {
        let out = extract(
            &LocalExtractor::new(NoOcr),
            INVOICE_EML.as_bytes(),
            "invoice.eml",
        )
        .unwrap();
        assert_eq!(out.method, Method::Email);
        assert_eq!(
            out.markdown,
            "# Your invoice\n\n\
             - From: Alex Example <alex@example.com>\n\
             - To: Sam Example <sam@example.com>, billing@example.com\n\
             - Cc: carol@example.com\n\
             - Date: Sat, 31 Jan 2026 10:00:00 +0000\n\n\
             Your total is 42.50 CAD.\n\
             Thanks!\n"
        );
    }

    #[test]
    fn email_encodings_are_decoded() {
        let eml = "From: =?UTF-8?B?w4lsaXNlIEV4YW1wbGU=?= <elise@example.com>\r\n\
            To: sam@example.com\r\n\
            Subject: =?ISO-8859-1?Q?Re=E7u_de_paiement?=\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/alternative; boundary=\"b1\"\r\n\
            \r\n\
            --b1\r\n\
            Content-Type: text/plain; charset=ISO-8859-1\r\n\
            Content-Transfer-Encoding: quoted-printable\r\n\
            \r\n\
            Montant d=FB : 12,50 =80\r\n\
            --b1\r\n\
            Content-Type: text/html; charset=UTF-8\r\n\
            Content-Transfer-Encoding: base64\r\n\
            \r\n\
            PHA+SFRNTCB2ZXJzaW9uPC9wPg==\r\n\
            --b1--\r\n";
        let out = extract(&LocalExtractor::new(NoOcr), eml.as_bytes(), "x.eml").unwrap();
        assert_eq!(
            out.markdown,
            "# Re\u{e7}u de paiement\n\n\
             - From: \u{c9}lise Example <elise@example.com>\n\
             - To: sam@example.com\n\n\
             Montant d\u{fb} : 12,50 \u{20ac}\n"
        );
    }

    #[test]
    fn html_only_email_is_stripped_to_text() {
        let eml = "From: shop@example.com\r\n\
            Subject: Order shipped\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: text/html; charset=utf-8\r\n\
            \r\n\
            <html><head><title>t</title><style>p { color: red }</style></head>\
            <body><script>alert('x')</script><p>Order&nbsp;#1234 &amp; co</p>\
            <p>Total: 9.99&euro;</p></body></html>\r\n";
        let out = extract(&LocalExtractor::new(NoOcr), eml.as_bytes(), "x.eml").unwrap();
        let body = out.markdown.split_once("\n\n").unwrap().1;
        let body = body.split_once("\n\n").unwrap().1;
        assert!(body.contains("Order\u{a0}#1234 & co"), "{body:?}");
        assert!(body.contains("Total: 9.99\u{20ac}"), "{body:?}");
        for dropped in ["<", "color", "alert"] {
            assert!(!body.contains(dropped), "{dropped}: {body:?}");
        }
    }

    #[test]
    fn email_attachments_are_listed_by_name_not_extracted() {
        let eml = "From: alex@example.com\r\n\
            Subject: Statement\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
            \r\n\
            --b1\r\n\
            Content-Type: text/plain\r\n\
            \r\n\
            See attached.\r\n\
            --b1\r\n\
            Content-Type: application/pdf; name=\"=?UTF-8?Q?statement_janvier.pdf?=\"\r\n\
            Content-Disposition: attachment\r\n\
            Content-Transfer-Encoding: base64\r\n\
            \r\n\
            JVBERi0xLjQ=\r\n\
            --b1\r\n\
            Content-Type: text/plain\r\n\
            Content-Disposition: attachment; filename=\"notes.txt\"\r\n\
            \r\n\
            secret attachment text\r\n\
            --b1\r\n\
            Content-Type: image/png\r\n\
            Content-Disposition: attachment\r\n\
            \r\n\
            x\r\n\
            --b1--\r\n";
        let out = extract(&LocalExtractor::new(NoOcr), eml.as_bytes(), "x.eml").unwrap();
        assert!(
            out.markdown.ends_with(
                "See attached.\n\n\
                 ## Attachments\n\n\
                 - statement janvier.pdf\n\
                 - notes.txt\n\
                 - (unnamed image/png)\n"
            ),
            "{}",
            out.markdown
        );
        assert!(!out.markdown.contains("secret"), "{}", out.markdown);
    }

    #[test]
    fn a_non_email_named_eml_fails_clearly() {
        assert_eq!(
            extract(
                &LocalExtractor::new(NoOcr),
                b"just some text\nno headers",
                "x.eml"
            ),
            Err(ExtractError::Failed(
                "not an email: no header fields".into()
            ))
        );
    }
}
