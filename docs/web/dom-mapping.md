# The DOM mapping (Web milestone B)

Every framework node becomes the element a browser already knows how to
present, focus, announce, and submit. There is no canvas renderer and no
emulated control: a button is a `<button>`, a check box is an `<input
type="checkbox">`, and the browser's own accessibility tree is what assistive
technology reads.

The mapping is `rustnative_web::dom::Realizer`. It produces
`rustnative_web::dom::Element`, the one browser tree format every path uses:
the HTML renderer writes it, the runtime realizes and patches it, generated
client views build it, WebAssembly subtrees send it, and the live mode streams
it. The generated JavaScript's `rn.el` helpers build the same elements from the
same inputs, and a test holds them equal.

## Elements

| Node | Element | Notes |
|---|---|---|
| `Label` | `<span>` | a `Heading` role at levels 1–6 is `<h1>`–`<h6>`; deeper headings are a `<span role="heading" aria-level>` |
| `Button` | `<button type="button">` | inside a form it becomes a submit button (Web milestone H) |
| `TextInput` | `<input type="text" name="key">` | |
| `Column`, `Row` | `<div>` | a flex container (see `layout-mapping.md`) |
| a `List` column/row whose children are all `ListItem`s | `<ul>` of `<li>` | a child that cannot be a list item is wrapped in one |
| a `Dialog` column | `<dialog open>` | |
| grid (`Node::grid`) | `<div>` | a grid container |
| virtual list | `<div>` scrolling | a spacer before and after the realized items keeps the list's scroll range, cut for a very long list (see `layout-mapping.md`) |
| `TabBar` | `<div role="tablist">` of `<button role="tab">` | the selected tab has `aria-selected="true"` and is the only one in the tab order |
| check box | `<label>` around `<input type="checkbox">` and its text | the label is laid out; the input has the id and the state |
| switch (`toggle`) | the same, with `role="switch"` | |
| radio | `<label>` around `<input type="radio">` | the radios directly in one container are one group, so arrow keys move between them; in a form the chosen one posts its key under the container's |
| slider | `<input type="range">` | |
| spinner | `<input type="number" step="1">` | |
| progress | `<progress max="100">` | no `value` while indeterminate |
| select | `<select>` | an empty hidden option while nothing is chosen |
| list box | `<select size>` | |
| date picker | `<input type="date">` | |
| separator | `<hr>` | |
| link | `<a>` | without its address, and with `role="link"`, while disabled |
| multi-line text | `<textarea>` | |
| image | `<img>` | an address in the application's image store, or a WebP `data:` URI for one of 64 by 64 pixels or fewer and in a subtree the browser renders, with its intrinsic `width` and `height`, so it reserves its space before it decodes |
| canvas | `<div>` with an inline `<svg>` | the draw list as SVG shapes; hit regions are transparent shapes with `data-region` |
| native surface, foreign object | `<div>` | with its accessible name, and `data-foreign` naming a foreign kind |

## Identity

Each keyed node's element has an `id`: its wire key (`key`, or `owner~key`
for a node a child component owns), prefixed with its tree's scope — nothing
for the page, `i0-` for the page's first interactive subtree, and so on. The
same key is the element's identity for keyed updates. Element ids are what
accessibility relationships point at.

`owner` is the component's number in the tree that rendered it. In a live or
WebAssembly subtree the page and the session or module each have a tree, so
there it is the component's key path below the subtree's root
(`i0-/form/size~field`), with `~` and spaces escaped, and both name the node
alike: the first frame finds the page's elements, and after a deploy the new
instance's. A name is one component's for as long as the session lasts: one that
comes to the path of an earlier one goes by its number (`i0-7~field`), so an
event on its way to the other finds nothing. So does one whose path is longer
than 512 bytes, and one mounted after 4096 others.

The browser tree carries no framework markup beyond that: no `data-` key on
every element, and no whitespace between elements, so the parsed document has
exactly the nodes the tree has and the runtime attaches by walking both.

## Accessibility

HTML semantics first, ARIA where HTML has none:

- a `role` attribute only when the node's role differs from what its element
  already is;
- the accessible name as `aria-label` unless it equals the visible text;
  the description as `aria-description`;
- a focusable node whose element is not focusable gets `tabindex="0"`; a
  button the model says is not focusable gets `tabindex="-1"`;
- range values as `aria-valuemin`/`-max`/`-now` where the element has no
  native value; checked, expanded, selected, busy, live-region,
  position-in-set, and level (of an item in a tree) states as their `aria-*`
  attributes;
- required as the HTML attribute on form controls, and `aria-required`
  elsewhere; disabled likewise;
- read-only as `readonly` on a text, number or date field, and as
  `aria-readonly` elsewhere (on a radio button, for which ARIA has none, as
  `aria-disabled`). A date has both, as Chromium does not tell assistive
  technology of its `readonly`. HTML does nothing with `readonly` on a check box, radio
  button, slider or select: the runtime takes back what a person does to one,
  and a select has its other options disabled. On a page without JavaScript a
  person can still tick such a box or move such a slider; in a form it posts
  what the page gave it all the same, from a hidden field. (Not in an island's
  markup inside a form.) That keeps an honest person's form right; a request
  can hold anything, and the handler decides what may change;
- `labelled_by`, `described_by`, and `controls` as `aria-labelledby`,
  `aria-describedby`, and `aria-controls`, resolved to the element ids of the
  named nodes (a key names a node of the naming node's own component, or
  nothing; a `RelationTarget`, which `ComponentContext::relation_target`
  makes, the node of the component that made it. In the props of an island
  or a WebAssembly subtree it names a node of the page that is in no island:
  one in another island is not found);
- the automation id as `data-automation-id`.

Hidden nodes carry the `hidden` attribute, which the base stylesheet makes
authoritative (`[hidden]{display:none!important}`), so a hidden node is gone
from the accessibility tree too.

## Verified

`crates/rustnative-web/tests/browser_dom.rs` renders every node kind under the
strict content security policy in headless Microsoft Edge and reads back the
browser's accessibility tree: heading level, button, named text box, checked
check box, switch, radio, slider, spinner, progress bar, combo box, link,
separator, and a list with its items; and no content-security-policy
violation.

## Islands, boundaries, and forms in a page

A page render (`rustnative_web::page`) marks three things the mapping
alone does not know:

- **An island** (a client component, a live subtree): its root element has
  `data-rn-i="{index}"`, and every element its component owns has the id
  `i{index}-{key}` — its key within the component, exactly as the browser's
  realizer names it, so the runtime attaches to the server's markup without
  a difference. A radio group inside an island is named by its container
  within the island, as in the browser.
- **A streamed boundary** (`pending`): a column keyed by the boundary,
  `aria-busy="true"` while it shows its fallback.
- **A form** (`form`): a `<form method="post" action>` in place of the
  column, with a hidden `_csrf` input first. Inside it a button is
  `<button type="submit" name="{name}" value="{key}">`, and an input has
  its name, so the browser submits them without JavaScript. The name is the
  node's key after the keys of the components between it and the form's own,
  joined by dots: `title`, `size.group`. A radio's value is its key, and its
  group's name is the container's. A field whose component is not inside the
  form's (it was given to the form's component by a parent) has its whole path
  from the page's root: `shop.name`. Two fields of one name, two options of a
  group with one value, or a field without a key, are reported in development.
  An island inside a form names its fields by its own keys only.
  A link or form whose address is refused (`javascript:` and the like) is
  reported in development too:
  the log names the node's key and the scheme, never the whole address.
