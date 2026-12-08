# Guidance languages

A route's maneuvers carry their text (`instruction`, `conciseInstruction`
and the `pre`/`post`/`alert` transition texts) in the language the request
asks for:

```json
{ "locations": [...], "profile": "wheeled", "options": { "language": "pl" } }
```

`options.language` is a language tag: `"pl"`, `"pl-PL"`, `"pt_BR"`, any
case. The engine reads its primary subtag (`pl`) and speaks that language
when it has it, English otherwise and when the option is absent. On the
command line, `wayfarer route --language pl`; in Rust,
`RouteOptions::default().with_language("pl")`. Only the text changes:
`instructionKey`, `instructionParameters`, `cardinalDirection` and every
other field are the same in every language, so a host that renders its own
text ([guidance.md](guidance.md)) is unaffected.

| Tag | Language |
|---|---|
| `en` | English (the default) |
| `cs` | Czech (Čeština) |
| `de` | German (Deutsch) |
| `es` | Spanish (Español) |
| `fr` | French (Français) |
| `it` | Italian (Italiano) |
| `nl` | Dutch (Nederlands) |
| `pl` | Polish (Polski) |
| `pt` | Portuguese (Português) |
| `ru` | Russian (Русский) |
| `uk` | Ukrainian (Українська) |

Hosts can list them at run time: `wayfarer::guidance_languages()` in Rust,
`guidanceLanguages` in the C ABI's `wayfarer_versions`.
`wayfarer::guidance_language(tag)` says which language a tag resolves to
(`None`: English).

## How a language is written

Each language is one file, `wayfarer/locales/<tag>.json`, compiled into the
library:

```json
{
  "name": "Polski",
  "englishName": "Polish",
  "phrases": {
    "turn.left": "Skręć w lewo",
    "turn.left.onto": "Skręć w lewo w: {road}",
    "toward": "{instruction}, w kierunku: {toward}",
    ...
  }
}
```

Every phrase is a whole template: the engine fills its `{placeholders}`
and never joins words itself, so word order, articles and punctuation are
the language's own. A maneuver with a road name uses the `.onto` (or
`.named`, `.on`, `.road`) form of its phrase, one without uses the bare
form. Signs are added by wrapping: `toward` and `via` take the instruction
said so far as `{instruction}` and add the signposted destination or road
number.

| Placeholder | Filled with |
|---|---|
| `{road}` | A road's name, else its number, exactly as in OpenStreetMap |
| `{toward}` | Where the signs point (`destination`, `destination:street`) |
| `{via}` | The signed road number (`destination:ref`, else the road's `ref`) |
| `{exit}` | An exit's number (`12`, `12A`) in `exit`; which exit to take (`1`, `2`, ...) in `roundabout.exit` |
| `{distance}` | Whole metres |
| `{number}` | The waypoint's index among the request's locations |
| `{heading}` | One of the language's `heading.*` phrases (a compass direction) |
| `{instruction}` | The instruction `toward` or `via` adds to |

Names are inserted as OpenStreetMap has them, in the nominative, and never
declined. Languages with grammatical case build their templates so a
nominative name reads correctly: with a colon (`Skręć w lewo w: Floriańska`,
`Поверните налево на: Тверская улица`) or in apposition to a generic noun
(`trajekt: {road}`). `heading.*` values are inserted into several
templates, so they carry whatever preposition those templates need
(`na północ`, `vers le nord`).

Travellers go on foot, by bicycle, by car, by truck and off road: prefer
verbs that fit every mode. "SSVG" is a product name and stays as it is.

## Adding a language

1. Copy `wayfarer/locales/en.json` to `wayfarer/locales/<tag>.json`, the
   tag being the language's two-letter ISO 639-1 code.
2. Set `name` (in the language itself) and `englishName`, and translate
   every phrase. Keep every key, in the same order, and in each template
   exactly the placeholders of its English one.
3. Add the file to `LANGUAGE_FILES` in `wayfarer/src/phrasebook.rs`
   (alphabetically after English) and to the table above.
4. Run `cargo test -p wayfarer --lib -- phrasebook guidance`. The tests fail on a
   missing, extra or misspelled key, a template whose placeholders differ
   from English, a stray brace, a key out of order, or a file in
   `locales/` that `LANGUAGE_FILES` does not list; and they route a leg
   with every kind of maneuver in every language.

A new phrase (a new kind of maneuver) is added to the `phrases!` list in
`phrasebook.rs`, with its placeholders, and to every language file.

Corrections from native speakers are welcome: a change to a language file
needs no code. English is the reference: its text is the engine's
documented output and tests pin it, so change it only on purpose.
