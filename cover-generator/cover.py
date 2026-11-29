"""Modelo de dominio y renderizado de portadas para Waterpolo TV.

Este módulo no depende de Textual: sólo define los datos (equipos, guidebook,
competiciones) y dibuja la portada con Pillow. Tanto la CLI (``cli.py``) como
la TUI (``app.py``) lo usan, de modo que el resultado final es idéntico en
ambos.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass, field
from functools import lru_cache
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont, ImageOps

BASE_DIR = Path(__file__).resolve().parent
LOGOS_DIR = BASE_DIR / "logos"
BACKGROUNDS_DIR = BASE_DIR / "background"
DEFAULT_OUTPUT_DIR = BASE_DIR / "output"
DEFAULT_TEAMS_PATH = BASE_DIR / "teams.json"

DEFAULT_TEAM = "CWE"
DEFAULT_AWAY_TEAM = "CNB"  # distinto del local: el formulario nace válido
FALLBACK_LOGO = "cwe.jpeg"

IMAGE_SUFFIXES = frozenset(
    {".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".tif", ".tiff"}
)

# Requiere Pillow >= 10.1 (ver requirements.txt).
RESAMPLE = Image.Resampling.LANCZOS
Font = ImageFont.FreeTypeFont | ImageFont.ImageFont


# =====================================================================
# LAYOUT DE LA PORTADA
# =====================================================================
CANVAS = (1280, 720)  # 16:9, tamaño de salida de TV

# Cajas de la portada, en píxeles: (izquierda, arriba, derecha, abajo).
TITLE_BANNER = (200, 40, 1080, 160)
SUBTITLE_BANNER = (300, 160, 980, 210)
SCORE_BAND = (100, 300, 1180, 500)
DATE_BANNER = (400, 600, 880, 670)

BANNER_PADDING = 40  # margen horizontal dentro de una franja
TITLE_TEXT = "WATERPOLO"

LOGO_SIZE = 170  # lado máximo del logo
LOGO_BAND_PADDING = 24  # margen entre la franja y la columna del logo
LOGO_GUTTER = 40  # separación entre el logo y el texto del marcador

# Tamaños de fuente (máximo -> mínimo). El tamaño final se ajusta al espacio.
TITLE_SIZE_RANGE = (100, 42)
SUBTITLE_SIZE_RANGE = (40, 22)
SCORE_SIZE_RANGE = (60, 26)
SCORE_NAMES_SIZE_RANGE = (34, 18)
SCORE_TALLY_SIZE_RANGE = (66, 30)
DATE_SIZE_RANGE = (50, 26)

COLOR_TITLE_BG = (10, 30, 80, 255)
COLOR_SUBTITLE_BG = (10, 30, 80, 235)
COLOR_SCORE_BG = (255, 255, 255, 255)
COLOR_DATE_BG = (200, 30, 30, 255)
COLOR_ON_DARK = (255, 255, 255, 255)
COLOR_ON_LIGHT = (10, 30, 80, 255)
COLOR_FALLBACK_BG = (0, 150, 220, 255)


# =====================================================================
# DATOS
# =====================================================================
@dataclass(frozen=True)
class Competition:
    key: str
    label: str  # texto que se graba en la portada
    radio_label: str  # texto corto del botón en la TUI


COMPETITIONS: dict[str, Competition] = {
    "m": Competition("m", "1ª DIV. MASCULINA", "Masculina"),
    "f": Competition("f", "1ª DIV. FEMENINA", "Femenina"),
}

DEFAULT_COMPETITION = "m"


@dataclass(frozen=True)
class Team:
    key: str  # ID estable: se usa en la CLI y en los desplegables
    name: str  # nombre que se graba en la portada
    logo: str  # fichero dentro de logos/
    city: str = ""
    active: bool = True  # False = retirado sin borrar (portadas antiguas siguen)
    competitions: tuple[str, ...] = ()  # vacío = juega en todas

    @property
    def logo_path(self) -> Path:
        return LOGOS_DIR / self.logo

    def plays(self, competition_key: str) -> bool:
        """¿Puede este equipo jugar en esa competición?"""
        return self.active and (
            not self.competitions or competition_key in self.competitions
        )


_TEAM_KEY_PATTERN = re.compile(r"^[A-Za-z0-9_-]+$")


def _parse_team(raw: object, index: int) -> Team:
    """Valida una entrada de ``teams.json`` y la convierte en ``Team``."""
    where = f"teams.json[{index}]"
    if not isinstance(raw, dict):
        raise ValueError(f"{where}: cada equipo debe ser un objeto, no {raw!r}")

    def _str(field_name: str, *, required: bool, default: str = "") -> str:
        value = raw.get(field_name, default)
        if value is None and not required:
            return ""
        if not isinstance(value, str) or not value.strip():
            if not required:
                raise ValueError(f"{where}: «{field_name}» debe ser texto no vacío")
            raise ValueError(f"{where}: falta «{field_name}» (texto no vacío)")
        return value.strip() if field_name in ("key", "name") else value

    key = _str("key", required=True)
    if not _TEAM_KEY_PATTERN.fullmatch(key):
        raise ValueError(
            f"{where}: clave {key!r} no válida; usa sólo letras, números, «-» y «_»"
        )
    name = _str("name", required=True)
    logo = _str("logo", required=True)
    if Path(logo).is_absolute() or ".." in Path(logo).parts:
        raise ValueError(f"{where}: «logo» debe ser una ruta relativa dentro de logos/")
    city = raw.get("city", "")
    if city is None:
        city = ""
    if not isinstance(city, str):
        raise ValueError(f"{where}: «city» debe ser texto")

    active = raw.get("active", True)
    if not isinstance(active, bool):
        raise ValueError(f"{where}: «active» debe ser true o false")

    competitions_raw = raw.get("competitions", [])
    if competitions_raw is None:
        competitions_raw = []
    if not isinstance(competitions_raw, list) or not all(
        isinstance(c, str) and c.strip() for c in competitions_raw
    ):
        raise ValueError(f"{where}: «competitions» debe ser una lista de claves")
    competitions = tuple(c.strip() for c in competitions_raw)

    return Team(
        key=key, name=name, logo=logo, city=city.strip(),
        active=active, competitions=competitions,
    )


def load_teams(path: Path | str = DEFAULT_TEAMS_PATH) -> dict[str, Team]:
    """Lee el registro de equipos desde un JSON.

    El fichero es una lista de objetos ``{key, name, logo, city?, active?,
    competitions?}``. Falla con un mensaje que indica la entrada culpable.
    """
    path = Path(path)
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise FileNotFoundError(
            f"No se encontró el registro de equipos: {path}. "
            f"Copia teams.json junto a cover.py o pasa otra ruta."
        ) from None
    except json.JSONDecodeError as exc:
        raise ValueError(f"{path} no es un JSON válido: {exc}") from None
    if not isinstance(raw, list):
        raise ValueError(f"{path} debe contener una lista de equipos, no {type(raw).__name__}")
    if not raw:
        raise ValueError(f"{path} está vacío: se necesita al menos un equipo")

    teams: dict[str, Team] = {}
    seen_names: dict[str, str] = {}  # nombre en minúsculas -> clave
    for index, entry in enumerate(raw):
        team = _parse_team(entry, index)
        if team.key in teams:
            raise ValueError(f"teams.json[{index}]: clave duplicada: {team.key!r}")
        lowered = team.name.casefold()
        if lowered in seen_names:
            raise ValueError(
                f"teams.json[{index}]: el nombre {team.name!r} ya lo usa "
                f"{seen_names[lowered]!r}; los nombres deben ser únicos "
                f"(se muestran en el desplegable)"
            )
        seen_names[lowered] = team.key
        teams[team.key] = team
    return teams


TEAMS: dict[str, Team] = load_teams()


def reload_teams(path: Path | str) -> dict[str, Team]:
    """Recarga el registro global desde otra ruta (CLI --teams, pruebas)."""
    global TEAMS
    TEAMS = load_teams(path)
    return TEAMS


def check_teams(
    teams: dict[str, Team] | None = None,
    logos_dir: Path | None = None,
) -> list[str]:
    """Revisa la coherencia entre el registro y la carpeta de logos.

    Devuelve una lista de problemas (vacía = todo bien). Comprueba logos
    que faltan, logos huérfanos, competiciones desconocidas y que haya al
    menos dos equipos activos para poder generar una portada.
    """
    teams = teams if teams is not None else TEAMS
    directory = Path(logos_dir) if logos_dir is not None else LOGOS_DIR
    issues: list[str] = []

    for team in teams.values():
        if not (directory / team.logo).is_file():
            issues.append(f"{team.key}: logo «{team.logo}» no encontrado en {directory.name}/")
        for comp in team.competitions:
            if comp not in COMPETITIONS:
                issues.append(
                    f"{team.key}: competición desconocida {comp!r} "
                    f"(opciones: {', '.join(sorted(COMPETITIONS))})"
                )
    referenced = {team.logo for team in teams.values()}
    if directory.is_dir():
        for path in sorted(directory.rglob("*")):
            if (
                path.is_file()
                and path.suffix.lower() in IMAGE_SUFFIXES
                and path.name not in referenced
            ):
                issues.append(
                    f"Logo huérfano: {path.name} no lo usa ningún equipo "
                    f"(añádelo a teams.json o bórralo)"
                )
    active = [t for t in teams.values() if t.active]
    if len(active) < 2:
        issues.append("Se necesitan al menos dos equipos activos para generar portadas")
    return issues


def team_options(
    active_only: bool = True, competition: str | None = None
) -> list[tuple[str, str]]:
    """Opciones ``(nombre, clave)`` para un ``Select`` de Textual.

    Por defecto sólo equipos activos, ordenados por nombre. ``competition``
    (``"m"`` / ``"f"``) filtra además por quienes juegan esa competición.
    """
    options = [
        team for team in TEAMS.values()
        if (not active_only or team.active)
        and (competition is None or team.plays(competition))
    ]
    return [(team.name, team.key) for team in sorted(options, key=lambda t: t.name.casefold())]


def get_team(key: str) -> Team:
    try:
        return TEAMS[key]
    except KeyError:
        raise ValueError(
            f"Equipo desconocido: {key!r}. Opciones: {', '.join(TEAMS)}"
        ) from None


def get_competition(key: str) -> Competition:
    try:
        return COMPETITIONS[key]
    except KeyError:
        raise ValueError(
            f"Competición desconocida: {key!r}. Opciones: "
            f"{', '.join(COMPETITIONS)}"
        ) from None


def competition_options() -> list[tuple[str, str]]:
    return [(c.radio_label, c.key) for c in COMPETITIONS.values()]


def background_options() -> list[tuple[str, str]]:
    """Imágenes de ``background/`` como ``(etiqueta, ruta relativa)``.

    Se recorren también los subdirectorios, para poder organizar los fondos
    por jornada o por instalación.
    """
    if not BACKGROUNDS_DIR.is_dir():
        return []
    relatives = sorted(
        (
            path.relative_to(BACKGROUNDS_DIR).as_posix()
            for path in BACKGROUNDS_DIR.rglob("*")
            if path.is_file() and path.suffix.lower() in IMAGE_SUFFIXES
        )
    )
    return [(relative, relative) for relative in relatives]


def default_background() -> str | None:
    """Primer fondo disponible, o ``None`` si la carpeta está vacía."""
    options = background_options()
    return options[0][1] if options else None


def resolve_background(name: str) -> Path:
    """Ruta absoluta de un fondo: absoluta tal cual, si no, dentro de ``background/``."""
    path = Path(name)
    return path if path.is_absolute() else BACKGROUNDS_DIR / path


@dataclass(frozen=True)
class CoverSpec:
    """Todo lo necesario para dibujar una portada."""

    home: Team
    away: Team
    home_goals: int
    away_goals: int
    matchday: int
    competition: Competition
    date: str
    background: str | None = None
    home_logo: str | None = None  # sobrescribe el logo del equipo
    away_logo: str | None = None

    def __post_init__(self) -> None:
        for field_name in ("home_goals", "away_goals", "matchday"):
            value = getattr(self, field_name)
            if not isinstance(value, int):
                raise TypeError(f"{field_name} debe ser un entero, no {value!r}")
            if value < 0:
                raise ValueError(f"{field_name} no puede ser negativo")

    @property
    def home_logo_name(self) -> str:
        return self.home_logo or self.home.logo

    @property
    def away_logo_name(self) -> str:
        return self.away_logo or self.away.logo

    @property
    def background_name(self) -> str:
        return self.background or default_background() or ""

    @property
    def subtitle(self) -> str:
        return f"{self.matchday}ª JORNADA • {self.competition.label}"

    @property
    def score_line(self) -> str:
        return f"{self.home.name}  {self.home_goals} - {self.away_goals}  {self.away.name}"

    @property
    def names_line(self) -> str:
        return f"{self.home.name}  vs  {self.away.name}"

    @property
    def tally_line(self) -> str:
        return f"{self.home_goals} - {self.away_goals}"

    @property
    def filename_stem(self) -> str:
        return sanitize_filename(
            f"{self.competition.label}_{self.matchday}_"
            f"{self.home.name}_vs_{self.away.name}"
        )


_ILLEGAL_FILENAME_CHARS = re.compile(r'[<>:"/\\|?*\x00-\x1f]')


def sanitize_filename(name: str, fallback: str = "portada") -> str:
    """Quita caracteres no válidos en nombres de archivo."""
    cleaned = _ILLEGAL_FILENAME_CHARS.sub("-", name)
    cleaned = re.sub(r"\s+", " ", cleaned).strip(" .")
    return cleaned or fallback


def unique_path(directory: Path, stem: str, suffix: str = ".jpg") -> Path:
    """Devuelve ``directory/stem+suffix`` evitando sobrescribir archivos."""
    candidate = directory / f"{stem}{suffix}"
    counter = 2
    while candidate.exists():
        candidate = directory / f"{stem} ({counter}){suffix}"
        counter += 1
    return candidate


@dataclass
class RenderResult:
    image: Image.Image
    warnings: list[str] = field(default_factory=list)


@dataclass(frozen=True)
class ResolvedLogo:
    path: Path | None
    substituted: bool = False
    note: str = ""


def resolve_logo(logo_name: str, *, strict: bool = False) -> ResolvedLogo:
    """Localiza el logo de un equipo.

    En modo estricto, un logo ausente es un error. Fuera de él, se recurre al
    escudo por defecto pero se informa del cambio para que no se publique una
    portada con el escudo equivocado sin que nadie se entere.
    """
    candidate = LOGOS_DIR / logo_name
    if candidate.is_file():
        return ResolvedLogo(candidate)

    if strict:
        raise FileNotFoundError(f"Logo no encontrado: {candidate}")

    fallback = LOGOS_DIR / FALLBACK_LOGO
    if fallback.is_file():
        return ResolvedLogo(
            fallback,
            substituted=True,
            note=f"Logo «{logo_name}» no encontrado; se usa «{FALLBACK_LOGO}»",
        )
    return ResolvedLogo(
        None,
        substituted=True,
        note=f"Logo «{logo_name}» no encontrado y tampoco hay escudo por defecto",
    )


# =====================================================================
# TIPOGRAFÍA
# =====================================================================
_FONT_CANDIDATES = (
    "Arial Bold.ttf",
    "arialbd.ttf",
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
    "/Library/Fonts/Arial Bold.ttf",
    "C:/Windows/Fonts/arialbd.ttf",
    "LiberationSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    "DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "Helvetica.ttc",
    "/System/Library/Fonts/Helvetica.ttc",
)


@lru_cache(maxsize=1)
def bold_font_path() -> str | None:
    """Primer nombre de fuente negrita disponible en el sistema."""
    for candidate in _FONT_CANDIDATES:
        try:
            ImageFont.truetype(candidate, 12)
        except OSError:
            continue
        return candidate
    return None


def font_source() -> str:
    """Descripción de la fuente en uso, para diagnóstico."""
    path = bold_font_path()
    return path or "fuente por defecto de Pillow"


@lru_cache(maxsize=128)
def load_font(size: int) -> Font:
    """Fuente negrita al tamaño pedido, con caché incluida."""
    path = bold_font_path()
    if path is not None:
        return ImageFont.truetype(path, size)
    return ImageFont.load_default(size=size)


def text_width(text: str, font: Font) -> float:
    return font.getlength(text)


def text_height(text: str, font: Font) -> float:
    _left, top, _right, bottom = font.getbbox(text)
    return bottom - top


def fit_font(
    text: str,
    *,
    max_width: float,
    size_range: tuple[int, int],
    max_height: float | None = None,
) -> tuple[Font, int]:
    """Mayor tamaño de ``size_range`` con el que ``text`` cabe en el espacio.

    Es la garantía de que ningún texto se solape con los logos ni se salga de
    su franja, por muy largos que sean los nombres de los equipos.
    """
    max_size, min_size = size_range
    for size in range(max_size, min_size - 1, -1):
        font = load_font(size)
        if text_width(text, font) > max_width:
            continue
        if max_height is not None and text_height(text, font) > max_height:
            continue
        return font, size
    return load_font(min_size), min_size


# =====================================================================
# RENDERIZADO
# =====================================================================
def score_area() -> tuple[float, float]:
    """Margen horizontal libre entre las dos columnas de logos."""
    left, _, right, _ = SCORE_BAND
    left_edge = left + LOGO_BAND_PADDING + LOGO_SIZE + LOGO_GUTTER
    right_edge = right - LOGO_BAND_PADDING - LOGO_SIZE - LOGO_GUTTER
    return left_edge, right_edge


def _load_background(
    background_name: str, *, strict: bool, warnings: list[str]
) -> Image.Image:
    if not background_name:
        message = f"No hay imágenes en {BACKGROUNDS_DIR.name}/"
        if strict:
            raise FileNotFoundError(message)
        warnings.append(f"{message}; se usa color plano")
        return Image.new("RGBA", CANVAS, COLOR_FALLBACK_BG)

    path = resolve_background(background_name)
    if not path.is_file():
        if strict:
            raise FileNotFoundError(f"Fondo no encontrado: {path}")
        warnings.append(f"Fondo «{background_name}» no encontrado; se usa color plano")
        return Image.new("RGBA", CANVAS, COLOR_FALLBACK_BG)

    try:
        with Image.open(path) as raw:
            # ImageOps.fit hace el recorte 'cover' manteniendo la proporción.
            return ImageOps.fit(raw.convert("RGBA"), CANVAS, method=RESAMPLE)
    except (OSError, ValueError) as exc:  # un fondo roto no debe tumbar la app
        if strict:
            raise
        warnings.append(f"No se pudo leer el fondo «{background_name}»: {exc}")
        return Image.new("RGBA", CANVAS, COLOR_FALLBACK_BG)


def _draw_banner(
    draw: ImageDraw.ImageDraw,
    text: str,
    box: tuple[int, int, int, int],
    *,
    background: tuple[int, int, int, int],
    color: tuple[int, int, int, int],
    size_range: tuple[int, int],
) -> None:
    """Franja horizontal con el texto centrado (y ajustado) dentro."""
    left, top, right, bottom = box
    center_x = (left + right) / 2
    center_y = (top + bottom) / 2
    available = (right - left) - 2 * BANNER_PADDING
    font, _ = fit_font(
        text,
        max_width=available,
        size_range=size_range,
        max_height=(bottom - top) - 8,
    )

    width = text_width(text, font)
    if width > available:  # la franja se ensancha para no recortar el texto
        left = center_x - width / 2 - BANNER_PADDING
        right = center_x + width / 2 + BANNER_PADDING

    draw.rectangle([(left, top), (right, bottom)], fill=background)
    draw.text((center_x, center_y), text, font=font, fill=color, anchor="mm")


def _paste_logo(
    image: Image.Image,
    path: Path | None,
    box: tuple[int, int, int, int],
    *,
    label: str,
    warnings: list[str],
) -> None:
    """Pega el logo centrado dentro de ``box``, respetando su proporción."""
    if path is None:
        warnings.append(f"Sin escudo para {label}")
        return

    try:
        with Image.open(path) as raw:
            logo = raw.convert("RGBA")
    except OSError as exc:  # un escudo roto no debe tumbar la app
        warnings.append(f"No se pudo cargar el escudo de {label} ({path.name}): {exc}")
        return

    left, top, right, bottom = box
    width, height = right - left, bottom - top
    logo.thumbnail((width, height), RESAMPLE)
    x = left + (width - logo.width) // 2
    y = top + (height - logo.height) // 2
    image.paste(logo, (x, y), logo)


def _draw_score(image: Image.Image, spec: CoverSpec) -> None:
    """Marcador centrado en el hueco libre entre los dos logos."""
    draw = ImageDraw.Draw(image)
    _left, top, _right, bottom = SCORE_BAND
    center_y = (top + bottom) / 2
    text_left, text_right = score_area()
    available = text_right - text_left
    center_x = (text_left + text_right) / 2

    font, _ = fit_font(spec.score_line, max_width=available, size_range=SCORE_SIZE_RANGE)
    if text_width(spec.score_line, font) <= available:
        draw.text(
            (center_x, center_y),
            spec.score_line,
            font=font,
            fill=COLOR_ON_LIGHT,
            anchor="mm",
        )
        return

    # Nombres largos: dos líneas (equipos arriba, marcador abajo).
    names_font, _ = fit_font(
        spec.names_line, max_width=available, size_range=SCORE_NAMES_SIZE_RANGE
    )
    tally_font, _ = fit_font(
        spec.tally_line, max_width=available, size_range=SCORE_TALLY_SIZE_RANGE
    )
    gap = 46
    draw.text(
        (center_x, center_y - gap),
        spec.names_line,
        font=names_font,
        fill=COLOR_ON_LIGHT,
        anchor="mm",
    )
    draw.text(
        (center_x, center_y + gap),
        spec.tally_line,
        font=tally_font,
        fill=COLOR_ON_LIGHT,
        anchor="mm",
    )


def render_cover(spec: CoverSpec, *, strict: bool = False) -> RenderResult:
    """Dibuja la portada y devuelve la imagen más los avisos encontrados."""
    warnings: list[str] = []

    if bold_font_path() is None:
        warnings.append(
            "No hay fuente negrita del sistema; se usa la de Pillow y el "
            "diseño puede variar"
        )

    background = _load_background(spec.background_name, strict=strict, warnings=warnings)
    draw = ImageDraw.Draw(background)

    _draw_banner(
        draw,
        TITLE_TEXT,
        TITLE_BANNER,
        background=COLOR_TITLE_BG,
        color=COLOR_ON_DARK,
        size_range=TITLE_SIZE_RANGE,
    )
    _draw_banner(
        draw,
        spec.subtitle,
        SUBTITLE_BANNER,
        background=COLOR_SUBTITLE_BG,
        color=COLOR_ON_DARK,
        size_range=SUBTITLE_SIZE_RANGE,
    )

    left, top, right, bottom = SCORE_BAND
    draw.rectangle([(left, top), (right, bottom)], fill=COLOR_SCORE_BG)

    home_logo = resolve_logo(spec.home_logo_name, strict=strict)
    away_logo = resolve_logo(spec.away_logo_name, strict=strict)
    for logo, team in ((home_logo, spec.home), (away_logo, spec.away)):
        if logo.substituted:
            warnings.append(f"{team.name}: {logo.note}")

    logo_top = top + LOGO_BAND_PADDING
    logo_bottom = bottom - LOGO_BAND_PADDING
    _paste_logo(
        background,
        home_logo.path,
        (left + LOGO_BAND_PADDING, logo_top, left + LOGO_BAND_PADDING + LOGO_SIZE, logo_bottom),
        label=spec.home.name,
        warnings=warnings,
    )
    _paste_logo(
        background,
        away_logo.path,
        (right - LOGO_BAND_PADDING - LOGO_SIZE, logo_top, right - LOGO_BAND_PADDING, logo_bottom),
        label=spec.away.name,
        warnings=warnings,
    )

    _draw_score(background, spec)
    draw = ImageDraw.Draw(background)
    _draw_banner(
        draw,
        spec.date,
        DATE_BANNER,
        background=COLOR_DATE_BG,
        color=COLOR_ON_DARK,
        size_range=DATE_SIZE_RANGE,
    )

    return RenderResult(image=background.convert("RGB"), warnings=warnings)


def save_cover(
    spec: CoverSpec,
    *,
    directory: Path | None = None,
    overwrite: bool = False,
    strict: bool = False,
) -> tuple[Path, list[str]]:
    """Renderiza la portada y la guarda. Devuelve ruta y avisos."""
    target_dir = Path(directory) if directory is not None else DEFAULT_OUTPUT_DIR
    target_dir.mkdir(parents=True, exist_ok=True)

    result = render_cover(spec, strict=strict)
    path = (
        target_dir / f"{spec.filename_stem}.jpg"
        if overwrite
        else unique_path(target_dir, spec.filename_stem)
    )
    result.image.save(path, quality=95)
    return path, result.warnings


# =====================================================================
# INTEGRACIÓN CON EL ESCRITORIO
# =====================================================================
def open_folder(path: Path) -> None:
    """Abre ``path`` en el explorador de archivos del sistema.

    Lanza ``OSError`` si no se puede abrir, para que quien llama pueda
    avisar al usuario sin que la aplicación se caiga.
    """
    target = Path(path).expanduser()
    if sys.platform == "darwin":
        subprocess.run(["open", str(target)], check=True)
    elif sys.platform == "win32":
        os.startfile(str(target))  # type: ignore[attr-defined]
    else:
        subprocess.run(["xdg-open", str(target)], check=True)
