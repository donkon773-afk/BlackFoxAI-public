"""Build an opt-in GUI reasoning template without editing model weights.

This offline stdlib tool only creates a new file. Install its output as a
per-model Jinja override after testing it with the inference runtime. The
original template remains an exact byte suffix, including all vision/tool
formatting. Ordinary requests keep their existing thinking configuration.
"""
import argparse
import hashlib
from pathlib import Path


GUI_FAST_MARKER = "[BLACKFOX_GUI_FAST_V1]"

# Only an exact line in a system text value enables this profile. User, tool,
# assistant and image content never select it. The last tag deliberately has
# no right-side whitespace control: original leading whitespace is preserved.
GUARD_PREFIX = r"""{%- set blackfox_gui_fast_v1 = namespace(enabled=false) -%}
{%- for blackfox_message_v1 in messages -%}
  {%- if blackfox_message_v1 is mapping and blackfox_message_v1.get('role') == 'system' -%}
    {%- set blackfox_content_v1 = blackfox_message_v1.get('content') -%}
    {%- if blackfox_content_v1 is string -%}
      {%- set blackfox_text_v1 = blackfox_content_v1 | replace('\r\n', '\n') | replace('\r', '\n') -%}
      {%- if '\n[BLACKFOX_GUI_FAST_V1]\n' in ('\n' ~ blackfox_text_v1 ~ '\n') -%}
        {%- set blackfox_gui_fast_v1.enabled = true -%}
      {%- endif -%}
    {%- elif blackfox_content_v1 is iterable and blackfox_content_v1 is not mapping -%}
      {%- for blackfox_part_v1 in blackfox_content_v1 -%}
        {%- if blackfox_part_v1 is mapping and blackfox_part_v1.get('type') == 'text' and blackfox_part_v1.get('text') is string -%}
          {%- set blackfox_text_v1 = blackfox_part_v1.get('text') | replace('\r\n', '\n') | replace('\r', '\n') -%}
          {%- if '\n[BLACKFOX_GUI_FAST_V1]\n' in ('\n' ~ blackfox_text_v1 ~ '\n') -%}
            {%- set blackfox_gui_fast_v1.enabled = true -%}
          {%- endif -%}
        {%- endif -%}
      {%- endfor -%}
    {%- endif -%}
  {%- endif -%}
{%- endfor -%}
{%- if blackfox_gui_fast_v1.enabled -%}
  {%- set enable_thinking = false -%}
{%- endif %}"""


def build_gui_template(original: bytes) -> bytes:
    """Prefix a UTF-8 Jinja template, retaining its original bytes verbatim.

    Reapplying the same adapter is a no-op. This function does not interpret
    the model template or change its non-GUI settings. Runtime compatibility
    and its handling of ``enable_thinking`` must be checked before deployment.
    """
    if not isinstance(original, bytes):
        raise TypeError("original must be UTF-8 bytes")
    if not original:
        raise ValueError("original template is empty")
    original.decode("utf-8")
    prefix = GUARD_PREFIX.encode("utf-8")
    return original if original.startswith(prefix) else prefix + original


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Existing UTF-8 Jinja template")
    parser.add_argument("output", type=Path, help="New output file (never overwritten)")
    args = parser.parse_args()
    if args.source.resolve() == args.output.resolve():
        parser.error("source and output must be different files")
    original = args.source.read_bytes()
    result = build_gui_template(original)
    with args.output.open("xb") as target:
        target.write(result)
    print("Created GUI template:", args.output)
    print("Original SHA-256:", hashlib.sha256(original).hexdigest())
    print("Output SHA-256:", hashlib.sha256(result).hexdigest())


if __name__ == "__main__":
    main()
