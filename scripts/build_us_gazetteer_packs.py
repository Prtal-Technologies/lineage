#!/usr/bin/env python3
"""Builds the `us-counties` and `us-populated-places` gazetteer packs.

Reads the US Census Bureau Gazetteer Files (tab-separated, public domain):

    2024_Gaz_counties_national.txt   counties and county equivalents
    2024_Gaz_place_national.txt      incorporated places and CDPs

and the 2020 Census Place-by-County relationship file (pipe-separated,
public domain), which gives each place its county:

    national_place_by_county2020.txt

and writes two Lineage data packs (`docs/architecture/gazetteer-packs.md`):

    packs/us-counties/{manifest.json,counties.json,README.md}
    packs/us-populated-places/{manifest.json,places.json,README.md}

The output is deterministic: entries are sorted by Census GEOID, JSON is
compact with one entry per line, every file ends in LF, and manifest.json
carries the exact SHA-256 and byte size of every other file.

Usage:
    python3 -I scripts/build_us_gazetteer_packs.py --census-dir /tmp/census_gazetteer
    python3 -I scripts/build_us_gazetteer_packs.py --census-dir ... --check

`--check` rebuilds in memory and fails if the committed packs differ.
Only the Python standard library is used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

VINTAGE = "2024"
COUNTRY = "United States"
PACK_VERSION = "1.0.0"
MIN_APP_VERSION = "0.4.5-alpha"
AUTHOR = "Lineage"
LICENSE = "Public domain (US Government work, 17 U.S.C. 105)"
SOURCE = f"US Census Bureau, {VINTAGE} Gazetteer Files (public domain)"
ATTRIBUTION = (
    f"Source: US Census Bureau, {VINTAGE} Gazetteer Files "
    "(https://www.census.gov/geographies/reference-files/time-series/geo/gazetteer-files.html). "
    "Public domain; not endorsed by the Census Bureau."
)
COUNTIES_FILE = f"{VINTAGE}_Gaz_counties_national.txt"
PLACES_FILE = f"{VINTAGE}_Gaz_place_national.txt"
PLACE_COUNTY_FILE = "national_place_by_county2020.txt"

# USPS codes of the states, DC and the inhabited territories.
STATES = {
    "AL": "Alabama", "AK": "Alaska", "AZ": "Arizona", "AR": "Arkansas",
    "CA": "California", "CO": "Colorado", "CT": "Connecticut", "DE": "Delaware",
    "DC": "District of Columbia", "FL": "Florida", "GA": "Georgia", "HI": "Hawaii",
    "ID": "Idaho", "IL": "Illinois", "IN": "Indiana", "IA": "Iowa",
    "KS": "Kansas", "KY": "Kentucky", "LA": "Louisiana", "ME": "Maine",
    "MD": "Maryland", "MA": "Massachusetts", "MI": "Michigan", "MN": "Minnesota",
    "MS": "Mississippi", "MO": "Missouri", "MT": "Montana", "NE": "Nebraska",
    "NV": "Nevada", "NH": "New Hampshire", "NJ": "New Jersey", "NM": "New Mexico",
    "NY": "New York", "NC": "North Carolina", "ND": "North Dakota", "OH": "Ohio",
    "OK": "Oklahoma", "OR": "Oregon", "PA": "Pennsylvania", "RI": "Rhode Island",
    "SC": "South Carolina", "SD": "South Dakota", "TN": "Tennessee", "TX": "Texas",
    "UT": "Utah", "VT": "Vermont", "VA": "Virginia", "WA": "Washington",
    "WV": "West Virginia", "WI": "Wisconsin", "WY": "Wyoming",
    "PR": "Puerto Rico", "VI": "U.S. Virgin Islands", "GU": "Guam",
    "AS": "American Samoa", "MP": "Northern Mariana Islands",
    "UM": "U.S. Minor Outlying Islands",
}

# County-equivalent name suffix -> kind. Longest suffixes first.
COUNTY_SUFFIXES = [
    ("City and Borough", "city and borough"),
    ("Planning Region", "planning region"),
    ("Census Area", "census area"),
    ("Municipality", "municipality"),
    ("Municipio", "municipio"),
    ("Borough", "borough"),
    ("County", "county"),
    ("Parish", "parish"),
    ("Island", "island"),
    ("District", "district"),
]

# Place LSAD code -> (name suffix to strip, kind).
PLACE_LSAD = {
    "21": ("borough", "borough"),
    "25": ("city", "city"),
    "35": ("metro township", "metro township"),
    "37": ("municipality", "municipality"),
    "43": ("town", "town"),
    "47": ("village", "village"),
    "53": ("city and borough", "city and borough"),
    "55": ("comunidad", "comunidad"),
    "57": ("CDP", "census-designated place"),
    "62": ("zona urbana", "zona urbana"),
    "CG": ("consolidated government", "consolidated city"),
    "CN": ("corporation", "corporation"),
    "MG": ("metropolitan government", "consolidated city"),
    "UC": ("urban county", "urban county"),
    "UG": ("unified government", "consolidated city"),
}

# Trailing descriptions on LSAD 00 ("no suffix") names; longest first.
UNSUFFIXED_DESCRIPTIONS = [
    "metropolitan government", "consolidated government", "unified government",
    "metro government", "city", "town", "village",
]

# Statistical places, which give way to an incorporated place of the same name.
UNINCORPORATED = {"census-designated place", "comunidad", "zona urbana"}

BALANCE = " (balance)"
BALANCE_NOTE = (
    "Census “balance”: the consolidated city outside the separately "
    "incorporated places within it"
)
CT_NOTE = (
    "County equivalent since 2022; Connecticut's eight historical counties "
    "(Fairfield, Hartford, Litchfield, Middlesex, New Haven, New London, "
    "Tolland, Windham) have no government since 1960"
)


def clean(s: str) -> str:
    """Collapses whitespace (Census pads columns with trailing spaces)."""
    return " ".join(s.split())


def read_tsv(path: Path) -> list[dict[str, str]]:
    """Rows of a Census gazetteer file, every column stripped."""
    text = path.read_text(encoding="utf-8")
    lines = [line for line in text.splitlines() if line.strip()]
    header = [clean(h) for h in lines[0].split("\t")]
    rows = []
    for n, line in enumerate(lines[1:], start=2):
        cols = [clean(c) for c in line.split("\t")]
        if len(cols) != len(header):
            raise SystemExit(f"{path}:{n}: expected {len(header)} columns, got {len(cols)}")
        rows.append(dict(zip(header, cols)))
    return rows


def state_name(usps: str, where: str) -> str:
    try:
        return STATES[usps]
    except KeyError:
        raise SystemExit(f"{where}: unknown USPS code {usps!r}") from None


def coordinate(value: str, lo: float, hi: float, where: str) -> float:
    v = float(value)
    if not lo <= v <= hi:
        raise SystemExit(f"{where}: coordinate {value} out of range")
    return v


def strip_suffix(name: str, suffix: str) -> str | None:
    if name.endswith(" " + suffix) and len(name) > len(suffix) + 1:
        return name[: -len(suffix) - 1].rstrip()
    return None


def entry(name, kind, admin1, lat, lon, aliases=(), note=None, display=None,
          admin2=None) -> dict:
    """A gazetteer entry with fields in a fixed order."""
    e = {"name": name, "kind": kind}
    if display is not None:
        e["display"] = display
    elif admin1 is not None:
        if admin2 is not None:
            e["admin2"] = admin2
        e["admin1"] = admin1
    if display is None:
        e["country"] = COUNTRY
    aliases = [a for a in dict.fromkeys(aliases) if a and a != name]
    if aliases:
        e["aliases"] = aliases
    e["lat"] = lat
    e["lon"] = lon
    if note:
        e["note"] = note
    return e


def check_text(e: dict, where: str) -> None:
    for field in ("name", "admin2", "admin1", "country"):
        if field in e and ("," in e[field] or not e[field] or len(e[field]) > 300):
            raise SystemExit(f"{where}: bad {field} {e[field]!r}")
    for a in e.get("aliases", []):
        if "," in a or len(a) > 300:
            raise SystemExit(f"{where}: bad alias {a!r}")


def canonical_key(e: dict) -> str:
    text = e.get("display") or ", ".join(
        e[k] for k in ("name", "admin2", "admin1", "country") if k in e
    )
    return clean(text).lower()


# ---------------------------------------------------------------- counties


def county_entries(rows: list[dict[str, str]]) -> list[dict]:
    out = []
    for r in sorted(rows, key=lambda r: r["GEOID"]):
        where = f"county {r['GEOID']}"
        state = state_name(r["USPS"], where)
        name = r["NAME"]
        lat = coordinate(r["INTPTLAT"], -90, 90, where)
        lon = coordinate(r["INTPTLONG"], -180, 180, where)
        if r["USPS"] == "DC":
            # The District is its own county equivalent and state equivalent.
            e = entry(name, "federal district", None, lat, lon,
                      aliases=["Washington D.C."], display=f"{name}, {COUNTRY}")
        elif (base := strip_suffix(name, "city")) is not None:
            # Independent cities (Virginia, Baltimore, St. Louis): Census writes
            # "Alexandria city"; genealogical jurisdictions write "Alexandria".
            e = entry(base, "independent city", state, lat, lon, aliases=[name])
        elif name == "Carson City":
            e = entry(name, "consolidated city", state, lat, lon)
        else:
            kind = next((k for s, k in COUNTY_SUFFIXES if name.endswith(" " + s)), None)
            if kind is None:
                raise SystemExit(f"{where}: no county kind for {name!r}")
            note = CT_NOTE if kind == "planning region" else None
            e = entry(name, kind, state, lat, lon, note=note)
        check_text(e, where)
        out.append(e)
    return out


# ------------------------------------------------------------------ places


def split_place(name: str, lsad: str, where: str) -> tuple[str, str, list[str], str | None]:
    """(clean name, kind, aliases, note) of a Census place name."""
    note = None
    if name.endswith(BALANCE):
        name = name[: -len(BALANCE)]
        note = BALANCE_NOTE
    if lsad in PLACE_LSAD:
        suffix, kind = PLACE_LSAD[lsad]
        base = strip_suffix(name, suffix)
        if base is None:
            raise SystemExit(f"{where}: {name!r} does not end in {suffix!r}")
    elif lsad == "00":
        kind = "consolidated city" if note else "place"
        base = name
        for d in UNSUFFIXED_DESCRIPTIONS:
            if (b := strip_suffix(name, d)) is not None:
                base = b
                if d in ("city", "town", "village") and not note:
                    kind = d
                break
    else:
        raise SystemExit(f"{where}: unknown LSAD {lsad!r}")

    aliases: list[str] = []
    # "El Paso de Robles (Paso Robles)": the parenthesised name is the
    # common or former name.
    m = re.fullmatch(r"(.+?) \((.+)\)", base)
    if m:
        base = m.group(1)
        aliases.append(m.group(2))
    # "Islamorada, Village of Islands"; "Lynchburg, Moore County": names
    # may not contain commas, so keep the first part and the rest as alias.
    if "," in base:
        first, rest = (clean(p) for p in base.split(",", 1))
        base = first
        if not re.search(r"\bCounty\b", rest):
            aliases.append(rest)
    # Consolidated city-counties ("Nashville-Davidson",
    # "Louisville/Jefferson County"): the city's own name is an alias.
    if kind in ("consolidated city", "urban county") or note:
        m = re.match(r"([^-/]+)[-/]", base)
        if m:
            aliases.append(clean(m.group(1)))
    return clean(base), kind, aliases, note


def read_place_counties(path: Path) -> dict[str, set[tuple[str, str]]]:
    """Place GEOID (STATEFP + PLACEFP) -> {(county GEOID, 2020 county name)}
    from the 2020 Census Place-by-County relationship file."""
    lines = [l for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]
    header = lines[0].split("|")
    out: dict[str, set[tuple[str, str]]] = {}
    for n, line in enumerate(lines[1:], start=2):
        cols = line.split("|")
        if len(cols) != len(header):
            raise SystemExit(f"{path}:{n}: expected {len(header)} columns, got {len(cols)}")
        r = dict(zip(header, (clean(c) for c in cols)))
        out.setdefault(r["STATEFP"] + r["PLACEFP"], set()).add(
            (r["STATEFP"] + r["COUNTYFP"], r["COUNTYNAME"]))
    return out


def place_county(geoid: str, name: str, state: str,
                 place_counties: dict[str, set[tuple[str, str]]],
                 county_names: dict[str, str]) -> str | None:
    """The county (admin2) of a place lying in exactly one county, else None.

    The county reads as in the `us-counties` pack (the 2024 name, which
    keeps Puerto Rico's accents; "Alexandria city" is "Alexandria"). A
    Connecticut place keeps its 2020 historical county, as Connecticut's
    2024 county equivalents are planning regions. A county naming the place
    itself or its state (Carson City, the District of Columbia, Guam, the
    Virginia independent cities) is left out.
    """
    counties = place_counties.get(geoid, set())
    if len(counties) != 1:
        return None
    county_geoid, county = next(iter(counties))
    county = county_names.get(county_geoid, county)
    county = strip_suffix(county, "city") or county
    if county in (name, state):
        return None
    return county


def place_entries(rows: list[dict[str, str]],
                  place_counties: dict[str, set[tuple[str, str]]] | None = None,
                  county_names: dict[str, str] | None = None) -> list[dict]:
    place_counties = place_counties or {}
    county_names = county_names or {}
    built = []
    for r in sorted(rows, key=lambda r: r["GEOID"]):
        where = f"place {r['GEOID']}"
        state = state_name(r["USPS"], where)
        name, kind, aliases, note = split_place(r["NAME"], r["LSAD"], where)
        lat = coordinate(r["INTPTLAT"], -90, 90, where)
        lon = coordinate(r["INTPTLONG"], -180, 180, where)
        county = place_county(r["GEOID"], name, state, place_counties, county_names)
        e = entry(name, kind, state, lat, lon, aliases=aliases, note=note,
                  admin2=county)
        built.append((r, e))

    # Lineage drops a place whose canonical text repeats an earlier one.
    # The county already tells most same-named places of a state apart.
    # Places that would still collide (in one county, or with no single
    # county) keep the Census name ("Midway town" next to "Midway CDP");
    # where the Census itself repeats a name the internal point is added,
    # rather than guessing a county. The clean name stays an alias in both
    # cases.
    def rename(r, e, located):
        census = clean(r["NAME"].replace(",", " "))
        if located:
            ns = "N" if e["lat"] >= 0 else "S"
            ew = "E" if e["lon"] >= 0 else "W"
            census += f" ({abs(e['lat']):.2f}°{ns} {abs(e['lon']):.2f}°{ew})"
        return entry(census, e["kind"], e["admin1"], e["lat"], e["lon"],
                     aliases=[e["name"], *e.get("aliases", [])], note=e.get("note"),
                     admin2=e.get("admin2"))

    def counts(items):
        c: dict[str, int] = {}
        for _, e in items:
            c[canonical_key(e)] = c.get(canonical_key(e), 0) + 1
        return c

    # When exactly one of the colliding places is incorporated ("Salem
    # city" and "Salem CDP"), it keeps the plain name.
    groups: dict[str, list[dict]] = {}
    for _, e in built:
        groups.setdefault(canonical_key(e), []).append(e)

    def keeps_name(e):
        group = groups[canonical_key(e)]
        if len(group) == 1:
            return True
        incorporated = [g for g in group if g["kind"] not in UNINCORPORATED]
        return len(incorporated) == 1 and incorporated[0] is e

    built = [(r, e if keeps_name(e) else rename(r, e, False)) for r, e in built]
    census_counts = counts(built)
    built = [(r, rename(r, e, True) if census_counts[canonical_key(e)] > 1 else e)
             for r, e in built]
    out, seen = [], set()
    for r, e in built:
        key = canonical_key(e)
        if key in seen:
            raise SystemExit(f"place {r['GEOID']}: duplicate place {key!r}")
        seen.add(key)
        check_text(e, f"place {r['GEOID']}")
        out.append(e)
    return out


# ------------------------------------------------------------------ output


def data_json(dataset_name: str, entries: list[dict]) -> bytes:
    """Compact gazetteer JSON, one entry per line (small diffs), LF only."""
    dataset = {"name": dataset_name, "version": VINTAGE, "source": SOURCE}
    head = json.dumps({"gazetteer_format": 1, "dataset": dataset},
                      ensure_ascii=False, separators=(",", ":"))
    lines = [json.dumps(e, ensure_ascii=False, separators=(",", ":")) for e in entries]
    text = head[:-1] + ',"entries":[\n' + ",\n".join(lines) + "\n]}\n"
    json.loads(text)  # sanity
    return text.encode("utf-8")


def readme(title: str, body: str) -> bytes:
    return (f"# {title}\n\n{body.strip()}\n").encode("utf-8")


def manifest(pack_id, name, description, files: dict[str, bytes],
             attribution: str = ATTRIBUTION) -> bytes:
    m = {
        "pack_format_version": 1,
        "id": pack_id,
        "name": name,
        "version": PACK_VERSION,
        "category": "gazetteer",
        "description": description,
        "author": AUTHOR,
        "license": LICENSE,
        "attribution": attribution,
        "min_app_version": MIN_APP_VERSION,
        "files": [
            {"path": p, "sha256": hashlib.sha256(b).hexdigest(), "size": len(b)}
            for p, b in sorted(files.items())
        ],
    }
    return (json.dumps(m, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


COMMON_README = """
Install in Lineage with **Data Packs… → Install from Folder…**, choose this
folder, then enable the pack. Place autocomplete uses it immediately; nothing
is downloaded and nothing is compiled into the app.

Generated by `scripts/build_us_gazetteer_packs.py` from the US Census Bureau
{vintage} Gazetteer Files (public domain). Coordinates are the Census internal
points (INTPTLAT / INTPTLONG, WGS 84). Do not edit by hand: regenerate, so
that `manifest.json` keeps the exact SHA-256 and size of every file.
"""


def build(census_dir: Path) -> dict[str, dict[str, bytes]]:
    county_rows = read_tsv(census_dir / COUNTIES_FILE)
    counties = county_entries(county_rows)
    places = place_entries(read_tsv(census_dir / PLACES_FILE),
                           read_place_counties(census_dir / PLACE_COUNTY_FILE),
                           {r["GEOID"]: r["NAME"] for r in county_rows})
    in_county = sum(1 for e in places if "admin2" in e)
    common = COMMON_README.format(vintage=VINTAGE)

    c_files = {
        "counties.json": data_json(f"US Census Gazetteer {VINTAGE}: counties", counties),
        "README.md": readme("US Counties", f"""
All {len(counties):,} US counties and county equivalents of the {VINTAGE} Census
Gazetteer: counties, Louisiana parishes, Alaska boroughs and census areas,
Virginia independent cities, Puerto Rico municipios, Connecticut planning
regions and the District of Columbia. Each place reads like a genealogical
jurisdiction, for example `Autauga County, Alabama, United States`.
{common}"""),
    }
    p_files = {
        "places.json": data_json(f"US Census Gazetteer {VINTAGE}: places", places),
        "README.md": readme("US Populated Places", f"""
All {len(places):,} US populated places of the {VINTAGE} Census Gazetteer:
incorporated cities, towns, villages and boroughs, census-designated places
(CDPs) and Puerto Rico comunidades and zonas urbanas. The Census suffix becomes
the place's kind (`Abbeville city` is `Abbeville, Henry County, Alabama, United
States`, a city).

The county comes from the 2020 Census Place-by-County relationship file
(`{PLACE_COUNTY_FILE}`, public domain). The {in_county:,} places lying in
exactly one county carry it (`Crockett, Houston County, Texas, United States`;
Connecticut places keep their historical county); the other
{len(places) - in_county:,} have none: places spanning several counties
(`San Antonio, Texas, United States`), places missing from the 2020 file, and
places that are their own county equivalent (`Alexandria, Virginia, United
States`, an independent city). Places that
would otherwise read the same keep their Census name. Pair this pack with
`us-counties` for county-level jurisdictions.
{common}"""),
    }
    return {
        "us-counties": {
            **c_files,
            "manifest.json": manifest(
                "us-counties", "US Counties (Census 2024)",
                f"All {len(counties):,} US counties and county equivalents "
                "(states, DC and Puerto Rico) with coordinates.", c_files),
        },
        "us-populated-places": {
            **p_files,
            "manifest.json": manifest(
                "us-populated-places", "US Populated Places (Census 2024)",
                f"All {len(places):,} US incorporated places and census-designated "
                "places (states, DC and Puerto Rico) with coordinates and, "
                "where a place lies in one county, its county.", p_files,
                attribution=ATTRIBUTION[:-len(" Public domain; not endorsed by the Census Bureau.")]
                + " County: US Census Bureau, 2020 Census Place-by-County relationship file "
                "(https://www.census.gov/geographies/reference-files/time-series/geo/relationship-files.html). "
                "Public domain; not endorsed by the Census Bureau."),
        },
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--census-dir", type=Path, required=True,
                    help=f"folder holding {COUNTIES_FILE}, {PLACES_FILE} "
                         f"and {PLACE_COUNTY_FILE}")
    ap.add_argument("--out", type=Path,
                    default=Path(__file__).resolve().parent.parent / "packs",
                    help="packs folder (default: the repository's packs/)")
    ap.add_argument("--check", action="store_true",
                    help="fail if the packs on disk differ from a fresh build")
    args = ap.parse_args()

    packs = build(args.census_dir)
    stale = []
    for pack_id, files in packs.items():
        folder = args.out / pack_id
        for name, data in files.items():
            path = folder / name
            if args.check:
                if not path.is_file() or path.read_bytes() != data:
                    stale.append(str(path))
            else:
                folder.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
        print(f"{pack_id}: " + ", ".join(f"{n} {len(d):,} B" for n, d in sorted(files.items())))
    if stale:
        print("out of date:\n  " + "\n  ".join(stale), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
