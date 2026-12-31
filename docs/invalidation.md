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
| *C* renders alone and gives a root of another key, and its parent had handed *C*'s output to another child, or *C* had given what its parent handed to it as its own output | the parent too, after *C*, also where it had set nothing | `Child` (*C* its own) |
| `ComponentTree::render()` is called explicitly | every component | `Forced` |
| A component is created | it | `Initial` |

Guarantees that follow:

- **batching** (`C09`): all state changes caused by one event or message
  are visible in the same render pass; no component renders twice in one
  pass unless a provided value changed during it (a bounded second pass),
  or its parent rendered after it for the cause `Child` and gave it new
  props;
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

Content costs the same without anything set on it, once a root of another key
is given: by the child whose output was handed to another one (a form in a
card), as the card holds the old one, and by a child that had given what it
was handed as its own output (the card that passes its form on), as the form
stands there for its own sake too. Only the parent can say what stands where.
