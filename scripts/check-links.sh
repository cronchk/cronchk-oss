#!/usr/bin/env bash
# Check the internal links of the website (T25). It builds the site with
# scripts/website.sh into a temporary folder, then reads each HTML file: each
# internal href and src (an absolute URL of the site, a path from the root,
# or a relative path) must name a file of the site, and an anchor
# (#fragment) must name an id of the target page. External links are not
# checked. It needs python3.
#
# Usage: scripts/check-links.sh
set -euo pipefail

cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

scripts/website.sh "$work/site" >/dev/null
base_url=$(sed -n 's/^base_url *= *"\([^"]*\)".*/\1/p' website/config.toml)
[ -n "$base_url" ] || { echo "check-links: no base_url in website/config.toml" >&2; exit 1; }

python3 -I - "$work/site" "$base_url" <<'PY'
import html.parser
import os
import sys
import urllib.parse

# The real path: each page key and each target use the same form.
root, base_url = os.path.realpath(sys.argv[1]), sys.argv[2].rstrip("/")
# A link to the host of the site is internal, with each scheme and also with
# no scheme (`//host/...`).
site_host = urllib.parse.urlsplit(base_url).netloc


class Page(html.parser.HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.ids = set()
        self.links = []

    def handle_starttag(self, tag, attrs):
        for name, value in attrs:
            if name in ("id", "name") and value:
                self.ids.add(value)
            if name in ("href", "src") and value:
                self.links.append(value)


def parse(path):
    page = Page()
    with open(path, encoding="utf-8") as file:
        page.feed(file.read())
    return page


pages = {}
for folder, _, files in os.walk(root):
    for name in files:
        if name.endswith(".html"):
            path = os.path.normpath(os.path.join(folder, name))
            pages[path] = parse(path)


def target_file(page_path, link):
    """The file and the fragment of an internal link, or None for an external link."""
    parts = urllib.parse.urlsplit(link)
    if parts.netloc == site_host and parts.scheme in ("", "http", "https"):
        parts = parts._replace(scheme="", netloc="", path=parts.path or "/")
    elif parts.scheme or parts.netloc:
        return None
    path = urllib.parse.unquote(parts.path)
    if path == "":
        file = page_path
    elif path.startswith("/"):
        file = os.path.join(root, path.lstrip("/"))
    else:
        file = os.path.join(os.path.dirname(page_path), path)
    file = os.path.normpath(file)
    if os.path.isdir(file):
        file = os.path.join(file, "index.html")
    return file, urllib.parse.unquote(parts.fragment)


broken = []
checked = 0
for page_path, page in sorted(pages.items()):
    for link in page.links:
        if link.startswith(("mailto:", "tel:", "javascript:", "data:")):
            continue
        target = target_file(page_path, link)
        if target is None:
            continue
        checked += 1
        file, fragment = target
        where = os.path.relpath(page_path, root)
        if not file.startswith(root + os.sep):
            broken.append(f"{where}: {link} (outside the site)")
        elif not os.path.isfile(file):
            broken.append(f"{where}: {link} (no file)")
        elif fragment and file.endswith(".html") and fragment not in pages[file].ids:
            broken.append(f"{where}: {link} (no id #{fragment})")

for line in broken:
    print(f"check-links: broken link in {line}", file=sys.stderr)
if broken:
    sys.exit(1)
print(f"check-links: {checked} internal links in {len(pages)} pages, none broken")
PY
