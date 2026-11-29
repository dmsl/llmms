from fastapi import APIRouter
from fastapi.responses import JSONResponse
import ollama

from app.utils.text_utils import get_context_length

router = APIRouter()

@router.get("/get_models")
async def get_models():
    try:
        # List available models via ollama
        models = ollama.list().get("models", [])
        if not models:
            return JSONResponse({"error": "No models found"}, status_code=404)

        # Every installed model that can chat; embedding models cannot.
        formatted_models = []
        for model_name in sorted(model.model for model in models if model.model):
            try:
                # Get model details and determine context length
                model_details = ollama.show(model_name)
                context_length = get_context_length(model_details)
                capabilities = list(model_details.get("capabilities", []) or [])
            except Exception:
                context_length = -1
                capabilities = []

            if capabilities and "completion" not in capabilities:
                continue

            # Format model name for display
            model_id = model_name
            model_name_formatted = model_name.split(":")[0].replace("-", " ").title()

            formatted_models.append(
                {
                    "id": model_id,
                    "name": model_name_formatted,
                    "context_length": context_length,
                    "capabilities": capabilities,
                }
            )

        return JSONResponse({"models": formatted_models}, status_code=200)
    except Exception as e:
        return JSONResponse({"error": str(e)}, status_code=500)
