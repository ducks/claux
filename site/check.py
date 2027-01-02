"""Offline checks for the generated Zola output."""
from argparse import ArgumentParser
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlsplit
from xml.etree import ElementTree

parser = ArgumentParser()
parser.add_argument("--production", action="store_true")
production = parser.parse_args().production
root = Path(__file__).resolve().parent
public = root / "public"
origin = "https://claux.getmoist.dev"
routes = {"/"} | {f"/{p.stem}/" for p in (root / "content").glob("[!_]*.md")}


class Page(HTMLParser):
    def __init__(self, route):
        super().__init__()
        self.route = route
        self.headings = 0
        self.trackers = []
        self.current = []
        self.metadata = {}

    def handle_starttag(self, tag, attrs):
        data = dict(attrs)
        if tag == "script" and data.get("src") == "/gpd-analytics.js":
            self.trackers.append(data)
        if tag == "h1":
            self.headings += 1
        if data.get("aria-current") == "page":
            self.current.append(data["href"])
        if data.get("rel") == "canonical":
            self.metadata["canonical"] = data["href"]
        if data.get("name") == "description":
            self.metadata["description"] = data["content"]
        if tag == "img":
            assert "alt" in data
        for key in ("href", "src"):
            if key not in data:
                continue
            url = urlsplit(data[key])
            if url.netloc and url.netloc != urlsplit(origin).netloc:
                assert tag == "a" and url.scheme == "https", url
                continue
            assert url.path in routes or (public / url.path.lstrip("/")).is_file(), url


titles, descriptions = set(), set()
for route in routes:
    html = (public / route.strip("/") / "index.html").read_text()
    page = Page(route)
    page.feed(html)
    tracker = {
        "src": "/gpd-analytics.js",
        "defer": None,
        "data-gpd-host": urlsplit(origin).hostname,
        "data-endpoint": "https://stats.getmoist.dev/count",
        "data-hostname": "true",
    }
    assert page.trackers == ([tracker] if production else []), route
    assert page.headings == 1 and page.current == ([] if route == "/" else [route]), route
    assert page.metadata["canonical"] == origin + route, route
    descriptions.add(page.metadata["description"])
    titles.add(html.split("<title>")[1].split("</title>")[0])
assert len(titles) == len(descriptions) == len(routes)
assert {e.text for e in ElementTree.parse(public / "sitemap.xml").findall(".//{*}loc")} == {
    origin + route for route in routes
}
expected = {line.split()[2] for line in (root / "assets.sha256").read_text().splitlines()}
expected.update(p.name for p in (root / "static").glob("*") if p.is_file())
if production:
    expected.add("gpd-analytics.js")
    assert "gpd-analytics.js" not in (public / "404.html").read_text()
expected.update({"robots.txt", "sitemap.xml", "404.html"})
expected.update(route.lstrip("/") + "index.html" for route in routes)
assert {str(p.relative_to(public)) for p in public.rglob("*") if p.is_file()} == expected
print(f"Checked {len(routes)} pages, metadata, links, sitemap and asset inventory")
