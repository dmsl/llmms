import os
import re
import tempfile
import zipfile
from xml.etree import ElementTree
import fitz  # PyMuPDF

# A small .docx or .pptx can unpack to something huge.
MAX_UNPACKED_BYTES = 50 * 1024 * 1024


class Failure(str):
    """A message saying why a file could not be read, so it is never mistaken for the file's text."""


# Pages of a scanned PDF that are read; reading is slow.
OCR_MAX_PAGES = 30
_ocr_engine = None


def read_picture(source):
    """The text in a picture (a file path or the bytes of an image), found with a small OCR model."""
    global _ocr_engine
    if _ocr_engine is None:
        from rapidocr_onnxruntime import RapidOCR
        _ocr_engine = RapidOCR()
    found, _ = _ocr_engine(source)
    return "\n".join(line[1] for line in found or [])


def extract_text_from_pdf(pdf_path):
    pages = []
    scanned = 0
    with fitz.open(pdf_path) as pdf:
        for page in pdf:
            text = page.get_text("text")
            # A page that is only a picture has no text: read the picture.
            if len(text.strip()) < 20 and scanned < OCR_MAX_PAGES:
                scanned += 1
                text = read_picture(page.get_pixmap(dpi=150).tobytes("png"))
            pages.append(text)
    return "".join(pages)


def extract_text_from_image(file_path):
    try:
        return read_picture(file_path)
    except Exception as e:
        return Failure(f"Error extracting text from image: {str(e)}")


def looks_like_text(data):
    """Text has no zero bytes and is UTF-8, or at least has almost no control characters."""
    start = data[:8192]
    if not start or b"\0" in start:
        return False
    try:
        start.decode("utf-8")
        return True
    except UnicodeDecodeError as error:
        # The cut may fall inside a character.
        if error.start >= len(start) - 3:
            return True
    control = sum(1 for byte in start if byte < 9 or 13 < byte < 32 and byte != 27)
    return control / len(start) < 0.01


# .docx and .pptx are zip files of XML: paragraphs (<p>) holding text runs (<t>).
def extract_text_from_office(file_path, part_pattern):
    with zipfile.ZipFile(file_path) as archive:
        parts = [info for info in archive.infolist() if re.fullmatch(part_pattern, info.filename)]
        if sum(info.file_size for info in parts) > MAX_UNPACKED_BYTES:
            return Failure("Error processing file: the document is too large")
        # slide2 before slide10
        parts.sort(key=lambda info: [int(n) for n in re.findall(r"\d+", info.filename)])
        lines = []
        for info in parts:
            for paragraph in ElementTree.fromstring(archive.read(info)).iter():
                if paragraph.tag.endswith("}p"):
                    lines.append("".join(node.text or "" for node in paragraph.iter() if node.tag.endswith("}t")))
    return "\n".join(line for line in lines if line.strip())


def handle_text_extraction(file):
    temp_file_path = None
    try:
        filename = file.filename.lower()
        suffix = os.path.splitext(filename)[1]
        with tempfile.NamedTemporaryFile(delete=False, suffix=suffix) as temp_file:
            temp_file_path = temp_file.name
        file.save(temp_file_path)

        if filename.endswith(".pdf"):
            return extract_text_from_pdf(temp_file_path)
        if filename.endswith(".docx"):
            return extract_text_from_office(temp_file_path, r"word/document\.xml")
        if filename.endswith(".pptx"):
            return extract_text_from_office(temp_file_path, r"ppt/slides/slide\d+\.xml")
        if filename.endswith((".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp", ".webp")):
            return extract_text_from_image(temp_file_path)
        # Anything else is read when it is text: source code, scripts, LaTeX, logs, data.
        with open(temp_file_path, "rb") as other_file:
            data = other_file.read()
        if looks_like_text(data):
            return data.decode("utf-8", errors="replace")
        return Failure("Unsupported file format. Please upload a PDF, DOCX, PPTX, an image or a text file.")

    except Exception as e:
        return Failure(f"Error processing file: {str(e)}")

    finally:
        # The upload must not stay on disk, including when extraction fails.
        if temp_file_path and os.path.exists(temp_file_path):
            os.unlink(temp_file_path)
