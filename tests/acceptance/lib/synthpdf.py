"""Stdlib writer for small synthetic PDFs (PDF 1.4, Helvetica, WinAnsiEncoding).

Only fake data: no real CPF, NIT or person names. Canary strings let the leak scan
prove the server never echoes PDF text back to the client.
"""

CNIS_PAGES = [
    [
        "CNIS - Extrato Previdenciário",
        "Cadastro Nacional de Informações Sociais",
        "Nome: CANARY_PDF_NOME_5521",
        "Documento: CANARY_PDF_DOC_5522",
        "Vínculo empregatício - remuneração (fictícia): R$ 1.234,56",
        "01/2001 Empresa Fictícia Alfa 1.234,56",
        "02/2001 Empresa Fictícia Alfa 1.300,00",
        "03/2001 Empresa Fictícia Alfa 1.350,10",
    ],
    [
        "CNIS - Extrato Previdenciário (continuação)",
        "03/2001 Empresa Fictícia Alfa 1.350,10",
        "04/2001 Empresa Fictícia Beta R$ 980,00",
        "05/2001 Empresa Fictícia Beta R$ 1.010,00",
        "Informações de contribuição individual",
    ],
    [
        "CNIS - Extrato Previdenciário (fim)",
        "05/2001 Empresa Fictícia Beta R$ 1.010,00",
        "06/2001 Empresa Fictícia Beta R$ 1.040,00",
        "Total de meses listados neste extrato: fictício",
    ],
]

OTHER_PAGES = [
    ["Relatório trimestral de vendas (documento sem relação)", "Região Norte - itens 12 e 14"],
    ["Lista de tarefas da semana", "Revisar orçamento de jardinagem"],
]

CANARIES = ["CANARY_PDF_NOME_5521", "CANARY_PDF_DOC_5522"]


def _escape(text):
    return text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")


def _content_stream(lines):
    # Text is cp1252 bytes; latin-1 maps each byte to one char, so the stream round-trips.
    ops = ["BT", "/F1 11 Tf", "14 TL", "50 760 Td"]
    for line in lines:
        raw = _escape(line).encode("cp1252")
        ops.append("(" + raw.decode("latin-1") + ") Tj T*")
    ops.append("ET")
    return "\n".join(ops).encode("latin-1")


def _build(pages):
    """pages: list of line-lists. Returns PDF bytes."""
    n = len(pages)
    # Object numbers: 1 catalog, 2 pages tree, 3 font, then (page, content) pairs.
    page_nums = [4 + 2 * i for i in range(n)]
    objects = {}
    objects[1] = b"<< /Type /Catalog /Pages 2 0 R >>"
    kids = " ".join(f"{num} 0 R" for num in page_nums)
    objects[2] = f"<< /Type /Pages /Kids [{kids}] /Count {n} >>".encode("ascii")
    objects[3] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
    for i, lines in enumerate(pages):
        page_num, content_num = page_nums[i], page_nums[i] + 1
        objects[page_num] = (
            f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            f"/Resources << /Font << /F1 3 0 R >> >> /Contents {content_num} 0 R >>"
        ).encode("ascii")
        stream = _content_stream(lines)
        objects[content_num] = (
            f"<< /Length {len(stream)} >>\nstream\n".encode("ascii") + stream + b"\nendstream"
        )

    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = {}
    for num in sorted(objects):
        offsets[num] = len(out)
        out += f"{num} 0 obj\n".encode("ascii") + objects[num] + b"\nendobj\n"
    xref_at = len(out)
    size = max(objects) + 1
    out += f"xref\n0 {size}\n".encode("ascii")
    out += b"0000000000 65535 f \n"
    for num in range(1, size):
        out += f"{offsets[num]:010d} 00000 n \n".encode("ascii")
    out += f"trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n".encode("ascii")
    return bytes(out)


def write_cnis_pdf(path):
    """3-page CNIS-like PDF. Returns expected values for the server's summary."""
    with open(path, "wb") as fh:
        fh.write(_build(CNIS_PAGES))
    all_lines = [line for page in CNIS_PAGES for line in page]
    month_tokens = [tok for line in all_lines for tok in line.split() if _is_month(tok)]
    return {
        "pages": len(CNIS_PAGES),
        "distinct_month_tokens": len(set(month_tokens)),
        "canaries": list(CANARIES),
    }


def write_other_pdf(path):
    with open(path, "wb") as fh:
        fh.write(_build(OTHER_PAGES))
    return {"pages": len(OTHER_PAGES)}


def _is_month(tok):
    if len(tok) != 7 or tok[2] != "/":
        return False
    mm, yyyy = tok[:2], tok[3:]
    return mm.isdigit() and yyyy.isdigit() and 1 <= int(mm) <= 12
