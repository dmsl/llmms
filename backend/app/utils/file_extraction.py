import os
import tempfile
from PIL import Image
import pytesseract
import fitz  # PyMuPDF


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
        if filename.endswith(".txt"):
            with open(temp_file_path, "r", encoding="utf-8") as txt_file:
                return txt_file.read()
        if filename.endswith((".png", ".jpg", ".jpeg", ".tiff", ".bmp")):
            return extract_text_from_image(temp_file_path)
        return "Unsupported file format. Please upload PDF, TXT, or image."

    except Exception as e:
        return f"Error processing file: {str(e)}"

    finally:
        # The upload must not stay on disk, including when extraction fails.
        if temp_file_path and os.path.exists(temp_file_path):
            os.unlink(temp_file_path)
