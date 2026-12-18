"""Rebuilds the website's structured data (the JSON-LD block in site/index.html).

Search engines and AI assistants read this block to describe Ncompute and to answer questions
about it. The questions and answers are taken from the page's visible Questions section, so the
two always say the same. scripts/deploy-site.ps1 runs this before every upload.

    python scripts/site-data.py          rewrite the block if it changed
    python scripts/site-data.py --check  exit 1 if the block is out of date
"""

import html
import json
import re
import sys
from pathlib import Path

PAGE = Path(__file__).resolve().parent.parent / "site" / "index.html"
SITE = "https://ncompute.pages.dev/"
DOWNLOAD = "https://github.com/sagar2142/ncompute-releases/releases/latest"
BLOCK = re.compile(r'<script type="application/ld\+json">\n.*?\n</script>\n', re.S)


def text(fragment: str) -> str:
    return html.unescape(re.sub(r"<[^>]+>", "", fragment)).strip()


def structured_data(page: str) -> dict:
    version = re.search(r"Version (\d+\.\d+\.\d+)", page).group(1)
    questions = re.findall(r"<details><summary>(.*?)</summary><p>(.*?)</p></details>", page)
    if not questions:
        raise SystemExit("No questions found in the page")
    return {"@context": "https://schema.org", "@graph": [
        {"@type": "WebSite", "@id": SITE + "#website", "url": SITE, "name": "Ncompute", "inLanguage": "en",
         "publisher": {"@id": SITE + "#org"}},
        {"@type": "Organization", "@id": SITE + "#org", "name": "Ncompute", "url": SITE, "logo": SITE + "img/icon-256.png"},
        {"@type": "SoftwareApplication", "@id": SITE + "#app", "name": "Ncompute", "url": SITE,
         "description": "A Windows app that joins the computers you and your friends already own into one private "
                        "group, to chat with open AI models, fine-tune them with LoRA, and run Python and PyTorch jobs "
                        "on whichever computer has a free processor or graphics card.",
         "applicationCategory": "DeveloperApplication",
         "applicationSubCategory": "Distributed computing for AI and machine learning",
         "operatingSystem": "Windows 10, Windows 11 (64-bit)", "softwareVersion": version,
         "downloadUrl": DOWNLOAD, "installUrl": DOWNLOAD, "publisher": {"@id": SITE + "#org"},
         "image": SITE + "img/teach.png",
         "screenshot": [SITE + "img/teach.png", SITE + "img/chat.png", SITE + "img/limits.png"],
         "featureList": [
             "Chat with Hugging Face models such as Qwen2.5 and SmolLM2 on a computer of your group",
             "OpenAI-compatible API for your own programs",
             "Fine-tuning with LoRA from CSV, JSON or text, with 4-bit loading on small graphics cards",
             "PyTorch 2.14 and CUDA 13 training on NVIDIA graphics cards of the group",
             "One PyTorch model trained on 2 to 8 computers in rounds",
             "Hyperparameter sweeps with charts and early stopping",
             "Batch inference over files and CSV rows",
             "JupyterLab notebooks on a group computer",
             "Jobs in a locked sandbox with no access to the owner's files",
             "Per-computer limits for cores, memory and graphics card, game mode and a stop button"]},
        {"@type": "VideoObject", "@id": SITE + "#video", "name": "Ncompute in one minute",
         "description": "Idle computers become one pool: each owner stays in control, jobs go where they finish "
                        "first, and the work carries on when a machine drops out.",
         "thumbnailUrl": SITE + "img/video-poster.jpg", "uploadDate": "2026-12-18", "duration": "PT1M",
         "contentUrl": SITE + "video/ncompute-in-one-minute.mp4", "embedUrl": SITE + "#video"},
        {"@type": "FAQPage", "@id": SITE + "#questions", "mainEntity": [
            {"@type": "Question", "name": text(q), "acceptedAnswer": {"@type": "Answer", "text": text(a)}}
            for q, a in questions]},
    ]}


def main() -> int:
    page = PAGE.read_text(encoding="utf-8")
    blob = json.dumps(structured_data(page), ensure_ascii=False, indent=1).replace("</", "<\\/")
    block = f'<script type="application/ld+json">\n{blob}\n</script>\n'
    current = BLOCK.search(page)
    if current and current.group(0) == block:
        print("structured data is up to date")
        return 0
    if "--check" in sys.argv:
        print("structured data is out of date: run python scripts/site-data.py")
        return 1
    page = BLOCK.sub(lambda _: block, page, count=1) if current else page.replace("<style>", block + "<style>", 1)
    PAGE.write_text(page, encoding="utf-8", newline="\n")
    print("structured data rewritten")
    return 0


if __name__ == "__main__":
    sys.exit(main())
