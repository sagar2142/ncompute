"""Keeps the website in step with itself, from the version shown on the page ("Version X.Y.Z").

- The Download buttons (and llms.txt) link straight to that version's installer on GitHub, so a
  click downloads the file. After a release, change the version line and run this.
- The structured data (the JSON-LD block in site/index.html) that search engines and AI assistants
  read is rebuilt from the page's visible Questions section, so the two always say the same.

scripts/deploy-site.ps1 runs this before every upload.

    python scripts/site-data.py          rewrite what is out of date
    python scripts/site-data.py --check  exit 1 if something is out of date
"""

import html
import json
import re
import sys
from pathlib import Path

PAGE = Path(__file__).resolve().parent.parent / "site" / "index.html"
LLMS = PAGE.parent / "llms.txt"
SITE = "https://ncompute.pages.dev/"
INSTALLER = re.compile(r"https://github\.com/sagar2142/ncompute-releases/releases/download/v[0-9.]+/Ncompute_[0-9.]+_x64-setup\.exe")
BLOCK = re.compile(r'<script type="application/ld\+json">\n.*?\n</script>\n', re.S)


def version_of(page: str) -> str:
    return re.search(r"Version (\d+\.\d+\.\d+)", page).group(1)


def installer(version: str) -> str:
    return f"https://github.com/sagar2142/ncompute-releases/releases/download/v{version}/Ncompute_{version}_x64-setup.exe"


def text(fragment: str) -> str:
    return html.unescape(re.sub(r"<[^>]+>", "", fragment)).strip()


def structured_data(page: str) -> dict:
    version = version_of(page)
    download = installer(version)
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
         "downloadUrl": download, "installUrl": download, "publisher": {"@id": SITE + "#org"},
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


def updated_page(page: str) -> str:
    page = INSTALLER.sub(installer(version_of(page)), page)
    blob = json.dumps(structured_data(page), ensure_ascii=False, indent=1).replace("</", "<\\/")
    block = f'<script type="application/ld+json">\n{blob}\n</script>\n'
    if BLOCK.search(page):
        return BLOCK.sub(lambda _: block, page, count=1)
    return page.replace("<style>", block + "<style>", 1)


def main() -> int:
    page = PAGE.read_text(encoding="utf-8")
    llms = LLMS.read_text(encoding="utf-8")
    new_page = updated_page(page)
    new_llms = INSTALLER.sub(installer(version_of(page)), llms)
    if new_page == page and new_llms == llms:
        print(f"site is up to date for version {version_of(page)}")
        return 0
    if "--check" in sys.argv:
        print("site is out of date: run python scripts/site-data.py")
        return 1
    PAGE.write_text(new_page, encoding="utf-8", newline="\n")
    LLMS.write_text(new_llms, encoding="utf-8", newline="\n")
    print(f"site updated for version {version_of(page)}: download links and structured data")
    return 0


if __name__ == "__main__":
    sys.exit(main())
