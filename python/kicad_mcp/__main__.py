"""Entry point: `kicad-mcp` or `python -m kicad_mcp` runs the server over stdio."""

from kicad_mcp.server import create_server


def main() -> None:
    create_server().run("stdio")


if __name__ == "__main__":
    main()
