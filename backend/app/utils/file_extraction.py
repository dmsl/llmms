import os
import re
import tempfile
import zipfile
from xml.etree import ElementTree
from PIL import Image
import pytesseract
import fitz  # PyMuPDF

# A small .docx or .pptx can unpack to something huge.
MAX_UNPACKED_BYTES = 50 * 1024 * 1024


def extract_text_from_pdf(pdf_path):
    text = ""
    with fitz.open(pdf_path) as pdf:
        for page_num in range(pdf.page_count):
            page = pdf[page_num]
            text += page.get_text("text")
    return text


def extract_text_from_image(file_path):
    try:
        image = Image.open(file_path)
        return pytesseract.image_to_string(image)
    except Exception as e:
        return f"Error extracting text from image: {str(e)}"


# .docx and .pptx are zip files of XML: paragraphs (<p>) holding text runs (<t>).
def extract_text_from_office(file_path, part_pattern):
    with zipfile.ZipFile(file_path) as archive:
        parts = [info for info in archive.infolist() if re.fullmatch(part_pattern, info.filename)]
        if sum(info.file_size for info in parts) > MAX_UNPACKED_BYTES:
            return "Error processing file: the document is too large"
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
        if filename.endswith((".txt", ".md", ".markdown")):
            with open(temp_file_path, "r", encoding="utf-8") as txt_file:
                return txt_file.read()
        if filename.endswith((".png", ".jpg", ".jpeg", ".tiff", ".bmp")):
            return extract_text_from_image(temp_file_path)
        return "Unsupported file format. Please upload PDF, DOCX, PPTX, Markdown, TXT, or image."

    except Exception as e:
        return f"Error processing file: {str(e)}"

    finally:
        # The upload must not stay on disk, including when extraction fails.
        if temp_file_path and os.path.exists(temp_file_path):
            os.unlink(temp_file_path)
