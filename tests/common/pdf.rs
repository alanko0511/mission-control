//! Builds tiny PDFs in memory for tests, so no real documents are committed.
//!
//! Shared by the unit tests (`#[path]`-included from `src/extract`) and the
//! integration tests.

#![allow(dead_code)]

/// Page content. Every page is 200 x 100 pt.
pub enum Page {
    /// Text in Helvetica: a real text layer anydoc can extract.
    Text(&'static str),
    /// A black 50 x 50 pt square at (20, 20), drawn with vector operators.
    BlackBox,
    /// A full-page grayscale image and no text: looks like a scan.
    Scan,
    Blank,
}

pub fn with_pages(pages: &[Page]) -> Vec<u8> {
    // Fixed objects: 1 catalog, 2 page tree, 3 font, 4 image. Then a page
    // object and a content stream per page.
    let first_page = 5;
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", first_page + 2 * i))
        .collect();
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Image /Width 16 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &(0..128u8)
                .map(|i| if (i / 4) % 2 == 0 { 40 } else { 220 })
                .collect::<Vec<_>>(),
        ),
    ];
    for (i, page) in pages.iter().enumerate() {
        let content = match page {
            Page::Text(text) => format!("BT /F1 12 Tf 10 50 Td ({}) Tj ET", escape(text)),
            Page::BlackBox => "0 0 0 rg 20 20 50 50 re f".to_owned(),
            Page::Scan => "q 200 0 0 100 0 0 cm /Im1 Do Q".to_owned(),
            Page::Blank => String::new(),
        };
        let resources = match page {
            Page::Text(_) => "<< /Font << /F1 3 0 R >> >>",
            Page::Scan => "<< /XObject << /Im1 4 0 R >> >>",
            Page::BlackBox | Page::Blank => "<< >>",
        };
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] \
                 /Resources {resources} /Contents {} 0 R >>",
                first_page + 2 * i + 1
            )
            .into_bytes(),
        );
        objects.push(stream("", content.as_bytes()));
    }

    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}
