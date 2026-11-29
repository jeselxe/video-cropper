"""Interfaz de línea de comandos para generar portadas.

Uso típico::

    python cli.py -l CWE -v Navarra -gl 13 -gv 7 -j 19 -f "11/04/2026" -c m
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from cover import (
    COMPETITIONS,
    DEFAULT_COMPETITION,
    DEFAULT_OUTPUT_DIR,
    DEFAULT_TEAM,
    CoverSpec,
    check_teams,
    default_background,
    get_competition,
    get_team,
    open_folder,
    reload_teams,
    save_cover,
)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Generador de portadas Waterpolo TV")
    parser.add_argument("-l", "--local", default=DEFAULT_TEAM, help="Clave del equipo local")
    parser.add_argument("-v", "--visitante", default=DEFAULT_TEAM, help="Clave del equipo visitante")
    parser.add_argument("-gl", "--goles-local", type=int, default=None, help="Goles del local")
    parser.add_argument(
        "-gv", "--goles-visitante", type=int, default=None, help="Goles del visitante"
    )
    parser.add_argument("-j", "--jornada", type=int, default=None, help="Número de jornada")
    parser.add_argument("-f", "--fecha", default=None, help="Fecha del partido (texto libre)")
    parser.add_argument(
        "-c",
        "--competicion",
        choices=sorted(COMPETITIONS),
        default=DEFAULT_COMPETITION,
        help="Competición: %(choices)s",
    )
    parser.add_argument("-ll", "--logo-local", help="Fichero de logo en logos/ (opcional)")
    parser.add_argument("-lv", "--logo-visitante", help="Fichero de logo en logos/ (opcional)")
    parser.add_argument(
        "-bg",
        "--fondo",
        default=None,
        help=(
            "Imagen de fondo: nombre dentro de background/ o ruta absoluta. "
            "Por defecto, la primera de background/"
        ),
    )
    parser.add_argument("-o", "--salida", type=Path, default=DEFAULT_OUTPUT_DIR, help="Carpeta de salida")
    parser.add_argument("--sobrescribir", action="store_true", help="Sobrescribir si ya existe")
    parser.add_argument("--strict", action="store_true", help="Fallar si falta algún recurso")
    parser.add_argument(
        "--abrir", action="store_true", help="Abrir la carpeta de salida al terminar"
    )
    parser.add_argument(
        "--teams", type=Path, default=None, help="Usar otro teams.json (por defecto teams.json)"
    )
    parser.add_argument(
        "--list-teams", action="store_true", help="Listar los equipos y salir"
    )
    parser.add_argument(
        "--check-teams", action="store_true", help="Revisar teams.json y logos/ y salir"
    )
    return parser


def spec_from_args(args: argparse.Namespace) -> CoverSpec:
    if args.local == args.visitante:
        raise SystemExit("El equipo local y el visitante no pueden ser el mismo.")
    return CoverSpec(
        home=get_team(args.local),
        away=get_team(args.visitante),
        home_goals=args.goles_local,
        away_goals=args.goles_visitante,
        matchday=args.jornada,
        competition=get_competition(args.competicion),
        date=args.fecha,
        background=args.fondo or default_background(),
        home_logo=args.logo_local,
        away_logo=args.logo_visitante,
    )


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.teams is not None:
        try:
            reload_teams(args.teams)
        except (ValueError, FileNotFoundError) as exc:
            print(f"❌ {exc}", file=sys.stderr)
            return 1

    if args.list_teams:
        from cover import TEAMS

        for team in sorted(TEAMS.values(), key=lambda t: t.name.casefold()):
            estado = "" if team.active else " [inactivo]"
            ciudad = f" ({team.city})" if team.city else ""
            print(f"{team.key}: {team.name}{ciudad} -> {team.logo}{estado}")
        return 0

    if args.check_teams:
        issues = check_teams()
        if not issues:
            print("✅ teams.json y logos/ están coherentes")
            return 0
        for issue in issues:
            print(f"⚠️  {issue}")
        return 1

    missing = [
        flag
        for flag, value in (
            ("-gl/--goles-local", args.goles_local),
            ("-gv/--goles-visitante", args.goles_visitante),
            ("-j/--jornada", args.jornada),
            ("-f/--fecha", args.fecha),
        )
        if value is None
    ]
    if missing:
        print(f"❌ Faltan argumentos obligatorios: {', '.join(missing)}", file=sys.stderr)
        return 2
    try:
        spec = spec_from_args(args)
        path, warnings = save_cover(
            spec, directory=args.salida, overwrite=args.sobrescribir, strict=args.strict
        )
    except (ValueError, FileNotFoundError) as exc:
        print(f"❌ {exc}", file=sys.stderr)
        return 1

    for warning in warnings:
        print(f"⚠️  {warning}")
    print(f"✅ Portada generada: {path}")
    if args.abrir:
        try:
            open_folder(path.parent)
        except OSError as exc:
            print(f"⚠️  No se pudo abrir la carpeta: {exc}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())