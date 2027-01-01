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
| *C* is to render, or a component inside it, and its props hold content that has changed since it was handed it | the parent too, before *C*, which it hands the content as it is | `Child` (*C*: what it had to render for, else `Props`) |
| The same, and the content changes only in this pass | the one that the content is of, then the parent, then *C* | `Child` (*C*: what it had to render for, else `Props`) |
| *C* is to render, or a component inside it, and had given what it was handed as its own output | the parent too, after *C*, if *C* gives something else now | `Child` (*C* its own) |
| *C* renders alone and gives a root of another key, and its parent had handed *C*'s output to another child | the parent too, after *C*: that child may give it as its own | `Child` (*C* its own) |
| *C* renders alone and shows content that its props do not name (see "Content") | the parent too, after *C*, and so on, if need be, up to the one above them whose child the content is | `Child` |
| *C* renders, or a component inside it, and its parent gave *C*'s output away by another way than props, or may have (see "Content that gets there by another way than props") | the parent too, after *C*, if *C* gives something else now | `Child` (*C* its own) |
| A component shows something that was given away before it last changed | who gave it, in the next round | `Child` |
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

**`disabled(false)` switches on what the child has switched off.** In the line
above that is harmless: the form's root is a column, and the column says nothing
of it. Where the child's root is the button itself, one that disables itself once
it was pressed is enabled again as long as `self.sending` is false, and a second
press pays twice. `hidden(false)` shows what the child has hidden. So set it only
where it takes something away:

```rust
let pay = context.child::<PayButton>("pay");
if self.sending { pay.disabled(true) } else { pay }
```

This is to change: from outside, `false` will then say nothing (OWED.md,
"DECIDED").

## A value that is provided after the asking

Provide a value before you ask for the children that read it. After it, that works
too, and costs more. A child that is asked for first renders with what the
component provided the last time, and once more, in the next round, if that is
another value now. The first time there is none, so it renders with what is
provided further up, or with the key's default.

A child that is opened in the same render as the value changes has the old one
first, too. What it shows is right once the page rests. But what it did for the old
value is done, and what it keeps from its first render stays. Provide the value
first where that matters.

An effect of the child's that depends on the value runs for both: for the one that
was provided before, which then ends, and for the new one. Where the same is provided
as the last time, it runs once.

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
themselves (`Props: PartialEq`): each `Node` that is met says what it is.
Content in the props that this does not reach is found out later. It costs more
renders, and is not shown as it was either:

- content behind an `Rc` of something that is `Eq`, in a closure, or in a field
  that `eq` leaves out, is seen once the component shows it. Its parent then
  renders, and hands it over anew. Not where `eq` says that the new props are the
  old ones: then nothing is handed over, and the content goes back to what it was
  as soon as the component renders. An `eq` must not leave content out;
- from then on that component, and one whose props are not equal to themselves (a
  number that is not one, an `eq` that says no), counts as having all content
  that its parent asked for before it.

Neither is common. In the tests and examples of this repository, 166,000 times
that a component was made or given new props, none were unequal to themselves and
none hid their content; and in 11 of 3,960 renders a parent had to render first.

The output of one child in two places at once is a mistake: both have the same
nodes, and a node has one place.

### Content that gets there by another way than props

An output is a picture of its moment: the one that a child gave when its parent
asked for it. What a parent gives away in a preference, with `provide_env`, or in a
store that an effect of its sets, is that picture, and nobody can put a new one
into it but the parent. So:

**A component renders when something that it gave away has changed, and gives it
anew. Who reads it is then told, as of any new value.**

Some ways are not followed, and are [below](#ways-that-are-not-followed). Else
nobody has to say that a value has content in it. The runtime sees where an output
stands: in the one that asked for it, in the hands of another child, or somewhere
else, and what is somewhere else was given away. What follows from it:

- It costs who gave it one render, and who reads it one, for each time that the
  content changes, however many components are between them. The one that the
  content is of renders first: where it gives the same again, nobody else does.
- A component that takes something out of what a card gives, and shows that without
  the card, renders once more for a change of what the card gives. So it finds the
  button there disabled, or something else in its place, or nothing.
- A component that gives what it was handed as its own output, as one that only
  provides a value does, has given nothing away: the form in it renders alone.
- Where the runtime cannot tell, the component renders. So it does each time that
  a child of its has changed which it neither shows nor hands to anybody, or which
  it shows itself and has handed to another child that does not show it.
- Who reads it learns of it by what the value's `eq` says. A preference whose `eq`
  leaves its content out says that nothing is new.
- What was given away while nobody showed it may be as it was when it is shown
  again: then it is given anew in the next round of the same pass.

**A press is asked of who made the button, too.** It counts only if the component
that made the button showed it enabled when it last rendered. So a button that
disables itself, hides or goes once it was pressed is pressed once, whatever way it
went to where its window shows it, and however old it is there. So it is with a field
that is disabled or read only. A button that a component makes and does not show, but
only gives away, is of who shows it, and is as it is there. If the button is the whole of what that component gives,
what somebody else says of it from outside counts more, as
[above](#what-a-parent-sets-on-a-child): `disabled(false)`, `hidden(false)`, that it
is not read only, or a command of theirs.

#### Ways that are not followed

In the first four **a field can lose what is typed:** it shows the text that it had
once, each letter wipes out the one before, and its component has only the last one.

- **Kept in state.** A card copies the form that it is handed into its own state, and
  shows the copy:

  ```rust
  fn new(props: CardProps) -> Self {
      Self { shown: props.content.clone(), props }
  }
  // in `render`: wrong, each time the card renders the form is as it was at first
  Node::column("card", self.shown.clone())
  ```

  **What was typed is lost** as soon as the card renders, for a new title for example.
  Keep in state what decides the content, as whether the card is open, and take the
  content from the props:

  ```rust
  // in `render`: right
  Node::column("card", self.props.content.iter().filter(|_| self.is_open).cloned())
  ```

  So it is with a store that a click puts a form in, and not an effect: nobody does
  that again when the form changes. Put in the store which form is open, and ask for
  it where it is shown. A button in such a copy that has disabled itself looks
  enabled again, and takes no press.
- **Given twice.** A component gives a form as the whole of its own output, and
  hands the same form on with `provide_env`, in a store or in a preference, too. The
  page shows it from there, and not from the component. When the page renders, the
  form can go back to what it was. If the component later gives the form under a
  title, each letter typed into it can be lost, also while the page does not render.
  And if the component enables the form that it gives as its output, the one that is
  shown looks enabled and takes no press, where anybody on the page has a style
  class. Who only wants the form in the store gives a label or an empty box as its
  output.
- **Of a component that gives something else now.** A component gives a form as the
  whole of its output, and that goes into a store. While none of it is in the window
  the component begins to give something else, "Paid" for example. Who shows then
  what is in the store shows the form, and as it was, until the one that put it
  there renders again. A press on it is asked of the form, if that is still there.
  Let the component give a column of its own, with the form or the other thing in it.
- **Out of a card that lets it go.** A page takes a form out of a card's output, and
  hands that piece to a panel in its props. The card is shown, too, or stands nowhere
  and the page hands it whole to somebody who does not show it. Then the card lets the
  form go, or shows another, while the panel is closed. The panel opens, and shows the
  form as it was, until the page renders. If nobody asks for the form any more, its
  button looks enabled and takes no press. In a panel that was open by then it goes at
  once. Hand the whole card to the panel, and let that take the form out; or let the
  card itself give the form away.
- **Out of a card that opens unseen, or is shown itself.** A page takes a button out
  of a card's output, and shows it itself. As long as the card shows nothing, the page
  finds nothing; when the card then shows the button, the page is not told, and the
  button is missing until the page renders for something else. And where the page
  shows the card, too, and beside it a button that it handed to the card, it goes on
  with that button when the card has disabled it or shows it no more. Show the card
  alone, or let the card itself give the button away.
- **Out of a box that is off.** A component disables or hides a row with a button in
  it, and somebody takes the button out of the row and shows it alone. It looks
  enabled, and takes no press, as it is off for the component that made it. So it is
  where the button itself is off in there, and who took it out says
  `disabled(false)`, `hidden(false)` or that it is not read only, or gives it another
  command. You see that at the first press, as none counts. Take the whole row, or
  let the component that made the button enable it.
- **In a scoped value** (`provide_scoped`). Its readers are not told that there is
  a new one, so it stays as it was until the giver has rendered and the reader
  after it. That is a fault of the runtime's, to be mended.
- **In another window.** Content belongs to the window whose component asked for it.
  Shown in another one, a press on it may be answered there by a component that has
  nothing to do with it, and no error says so. Hand over the data, and ask for the
  component there. This, too, is to be mended.

Often the better thing to send up is what the content is made of, and to let the
one that shows it make it. Then the button is where it is shown, and no more
renders for it than for any other value:

```rust
// the screen: a preference is `Send`, which a callback is not, so it names a command
context.command(Command::new(PAY, "Pay").enabled(self.paid == 0));
context.prefer(&ACTIONS, Actions(vec![Action { label: "Pay".into(), command: PAY }]));

// the bar: shown disabled and refused as soon as the command is
Node::button("pay", action.label).with_command(action.command)
```

In a store the button's text, a `Callback` and whether it is enabled do the same.

These follow from what an output is:

- a message that carries content is kept in state by who receives it;
- what `deferred` makes of content is, until the work is done, what it made of the
  content before;
- a component that reads an output, its text or whether it is hidden, is not told
  when that changes. Hand the fact over as data, beside the content or without it;
- content has the environment of the one that asked for it, and not what the card
  around it provides.

### A panel that shows its content while it closes

Copying the content, to have something to show until the panel is gone, looks like
a good reason to keep it in state. It is not: the panel was handed the content when
it last got new props, so what was typed since is gone from the screen, and what is
typed into the copy is lost.

Let the page go on handing the content over, and tell the panel that it closes:

```rust
// the page, while `self.panel` is open or closing
let form = context.child_with_props("form", FormProps { closing }, Form::new);
context.child_with_props("panel", PanelProps { content: vec![form], closing, closed }, Panel::new)

// the panel: nothing in the frame takes a press, a key or the focus
Node::column("frame", self.props.content.clone()).disabled(self.props.closing)
```

Once it has faded out, the panel says so to the page (`closed`, a callback), which
then stops asking for the form. Two things to know:

- a shortcut of the form still works where no button shows its command. Tell the
  form that it closes, and have it declare the command with `enabled(false)`;
- assistive technology is still told of the form, as disabled. Nothing keeps a part
  of a page on the screen and out of the accessibility tree.
