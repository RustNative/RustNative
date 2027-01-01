# The invalidation contract

Exactly which components render for each kind of change. Every other
component is skipped and its previous output reused — spliced into its
parent's output, so a parent does not render because a child did (but see
"What a parent sets on a child"). The
contract is held by `crates/rustnative-core/tests/invalidation.rs`, and for
the cause `Child` by `tests/placed_children.rs` beside it, against
`ComponentTree::last_render_log`, which records each render with its
`RenderCause`.

| Change | Renders | Cause |
|---|---|---|
| An event delivered to component *C* | *C* | `Event` |
| A message (callback or task result) delivered to *C* | *C* | `Message` |
| *C*'s parent renders and passes props unequal to *C*'s current ones | the parent (for its own reason) and *C* | `Props` |
| *C*'s parent renders and passes equal props | the parent only; *C* is reused | — |
| An environment value changes (window root, or provided by an ancestor) | exactly the components that read that key last render | `Environment(key)` |
| A descendant publishes a different preference value | the ancestors that read that preference | `Preference(key)` |
| A container a component read the size classes of crosses a class boundary | that component | `Environment("rustnative.container-size")` |
| The theme changes | every component | `Theme` |
| The slice of a store that a component selected changes | that component | `Store` |
| A failure below an error boundary is contained at it | the boundary | `Failure` |
| *C* renders alone and gives another root, and its parent had set something on it | the parent too, after *C* | `Child` (*C* its own) |
| *C* is to render, or a component inside it, and its props hold content that has changed since it was handed it, or that is to render in the same pass | the parent too, before *C*, which it hands the content as it is | `Child` (*C*: `Props`) |
| *C* is to render, or a component inside it, and gives what it was handed as its own output | the parent too, before *C* | `Child` |
| *C* renders alone and gives a root of another key, and its parent had handed *C*'s output to another child | the parent too, after *C*: that child may give it as its own | `Child` (*C* its own) |
| *C* renders alone and shows content that its props do not name (see "Content") | the parent too, after *C*, and so on up to the one whose child the content is | `Child` |
| `ComponentTree::render()` is called explicitly | every component | `Forced` |
| A component is created | it | `Initial` |

Guarantees that follow:

- **batching** (`C09`): all state changes caused by one event or message
  are visible in the same render pass; no component renders twice in one
  pass unless a provided value changed during it (one more round for each
  such value, up to a limit), or its parent rendered after it for the cause
  `Child` and gave it new props;
- **reuse of native objects**: a skipped component's output is the same
  value as before, so the backend's diff for it is empty.

What this asks of components: render must be a function of the
component's own state, its props, and what it reads from the context
(environment, preferences, container sizes). State shared by other means —
an `Rc<RefCell<…>>` read during render — is invisible to invalidation;
route changes to it through a message, or through the shared-store
contract of Milestone 47.

## What a parent sets on a child

The node `context.child` and `child_with_props` return is the child's
output. A parent may set on it whatever a node has:

```rust
context.child::<PayForm>("pay").disabled(self.sending)
```

It lasts until the parent renders again and says something else. The child's
own renders do not end it, and it counts over what the child sets there
itself, also where both said the same at first. What that costs:

- where the child's root comes out as it was (what is in it does not
  matter), or only `hidden` and `with_item_index` were set on it: nothing,
  the child renders alone;
- where the root has changed: the parent renders after the child, in the
  same pass, and sets it on the new one.

A parent that wants to be left alone puts the child into a container and
sets it on that.

## Content

Content is the output of one child that the parent hands to another in its
props: a form in a card, the page of a tab.

```rust
let form = context.child::<PayForm>("pay");
context.child_with_props("card", vec![form], Card::new)
```

When the form renders, the card does not, nor does their parent: the new output
is put where the old one stood. But the card's props still have the old one. So
there is one rule:

**Before a component renders that has old content in its props, its parent
renders, and hands it the content as it is.**

What follows from it:

- It costs the parent one render for each time that the content *and then* the
  component that holds it have changed, and nothing while only one of them
  does: fields typed into in a card, a card that opens and closes. Content
  that gets a root of another key costs it a render each time.
- It holds also for a component that does not show the content at that time. A
  closed panel whose content has changed makes its parent render when it
  renders next, opened or not.
- Content that was made with other content is old with it: a card in a panel,
  once the form in the card has changed. What a parent was handed itself and
  hands on makes *its* parent render first, so the outermost giver renders
  first and each of them once.
- No component renders without end: in one round of a pass (there is one more
  for each provided value that changed, up to a limit) each renders at most once,
  and once more for each component above it that has to render after it.

Dear it is in one shape: many cards on one page, where a card and the content
in it change in turn. Each turn then renders the page. With 1,000 cards that is
7 times the instructions of changing the two without it, about as many as
rendering a page of 2,000 rows once. The way out is to make the card and its
content one component, which asks for the form and shows it in the card's frame:
the content then never leaves the one that asked for it.

Who was handed what, the runtime reads from the props, by comparing them with
themselves (`Props: PartialEq`): each `Node` that is met says what it is. What
that does not reach is found out later and costs more renders, never an old
output on the screen:

- content behind an `Rc` of something that is `Eq`, in a closure, or in a field
  that `eq` leaves out, is seen once the component shows it. Its parent then
  renders, and hands it over anew;
- from then on that component, and one whose props are not equal to themselves (a
  number that is not one, an `eq` that says no), counts as having all content
  that its parent asked for before it.

Neither is common. In the tests and examples of this repository, 166,000 times
that a component was made or given new props, none were unequal to themselves and
none hid their content; and in 11 of 3,960 renders a parent had to render first.

The output of one child in two places at once is a mistake: both have the same
nodes, and a node has one place.
