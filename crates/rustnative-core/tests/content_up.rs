//! What a screen gives to the window's bar (`docs/invalidation.md`,
//! "Content"): the data of a button and not the button, which the bar would
//! go on showing as it was. Where the button itself has to go up, who handles
//! its press holds to its own state and not to what is shown.

use rustnative_core::{
    Callback, Command, CommandId, Component, ComponentContext, ComponentTree, Event, Node, NodeId,
    Preference, PreferenceKey, Store,
};

const PAY: CommandId = CommandId::new("shop.pay");

/// A button said as data. A [`Callback`] is of one thread and a preference may
/// not be, so the button names a command, and who declares it says whether it
/// can be used.
#[derive(Debug, Clone, PartialEq)]
struct Action {
    label: String,
    command: CommandId,
}

/// What a screen wants in the bar.
#[derive(Debug, Clone, PartialEq)]
struct Bar<T>(Vec<T>);

impl<T: Clone + PartialEq + Send + Sync + std::fmt::Debug + 'static> Preference for Bar<T> {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

const ACTIONS: PreferenceKey<Bar<Action>> = PreferenceKey::new("shop.actions");
const BUTTONS: PreferenceKey<Bar<Node>> = PreferenceKey::new("shop.buttons");

/// A component without props, and how often it was paid if it is one that is.
macro_rules! component {
    ($name:ty, $message:ty, { $($more:item)* }) => {
        impl Component for $name {
            type Props = ();
            type Message = $message;
            fn new((): ()) -> Self {
                Self::default()
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::column("page", [])
            }
            $($more)*
        }
    };
}

/// What came of two presses on one button.
#[derive(Debug, PartialEq)]
struct Pressed {
    /// Whether it was shown as one that can be used, before each of them.
    usable: [bool; 2],
    taken: [bool; 2],
    paid: u64,
}

/// Presses what is keyed `pay` where it is shown, twice.
fn pressed_twice(mut tree: ComponentTree) -> Result<Pressed, &'static str> {
    let mut pressed = Pressed { usable: [false; 2], taken: [false; 2], paid: 0 };
    for at in 0..2 {
        let target = tree.find_node(None, "pay").ok_or("no button")?;
        tree.view().visit(&mut |node, _, _| {
            pressed.usable[at] |= node.id() == target && !node.is_disabled();
        });
        pressed.taken[at] = tree.dispatch(Event::Click { target });
    }
    pressed.paid = tree.inspected_states().into_values().filter_map(|paid| paid.as_u64()).sum();
    Ok(pressed)
}

/// Counted once; then shown disabled, and refused.
const ONCE: Pressed = Pressed { usable: [true, false], taken: [true, false], paid: 1 };

// ---- data, in a preference

#[derive(Default)]
struct Order {
    paid: u32,
}
component!(Order, (), {
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Command { id } if id == PAY) {
            self.paid += 1;
        }
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(self.paid.into())
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(PAY, "Pay").enabled(self.paid == 0));
        context.prefer(&ACTIONS, Bar(vec![Action { label: "Pay".into(), command: PAY }]));
        Node::label("paid", format!("Paid {} times", self.paid))
    }
});

#[derive(Default)]
struct Window;
component!(Window, (), {
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let actions = context.preference(&ACTIONS).map(|bar| bar.0).unwrap_or_default();
        let buttons = actions
            .into_iter()
            .map(|action| Node::button("pay", action.label).with_command(action.command));
        let bar = Node::row("bar", buttons);
        Node::column("window", [bar, context.child::<Order>("order")])
    }
});

#[test]
fn a_button_said_as_data_in_a_preference_is_pressed_once() -> Result<(), &'static str> {
    assert_eq!(pressed_twice(ComponentTree::new(Window))?, ONCE);
    Ok(())
}

// ---- data, in a store

/// What is in the store: here it can be a callback.
#[derive(Clone, PartialEq)]
struct Offer {
    label: String,
    enabled: bool,
    press: Callback<()>,
}

#[derive(Clone, PartialEq)]
struct Offers(Store<Option<Offer>>);

struct Sale {
    offers: Offers,
    paid: u32,
}

impl Component for Sale {
    type Props = Offers;
    type Message = ();
    fn new(offers: Offers) -> Self {
        Self { offers, paid: 0 }
    }
    fn props(&self) -> &Offers {
        &self.offers
    }
    fn set_props(&mut self, offers: Offers) {
        self.offers = offers;
    }
    fn view(&self) -> Node {
        Node::label("paid", format!("Paid {} times", self.paid))
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.paid += 1;
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(self.paid.into())
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let offer =
            Offer { label: "Pay".into(), enabled: self.paid == 0, press: context.callback() };
        let store = self.offers.0.clone();
        context.effect("offer", offer.clone(), move |_| {
            store.set(Some(offer));
            Box::new(|| {})
        });
        self.view()
    }
}

struct Counter {
    offers: Offers,
}

impl Default for Counter {
    fn default() -> Self {
        Self { offers: Offers(Store::new("offers", None)) }
    }
}
component!(Counter, (), {
    fn update(&mut self, event: Event) {
        if event == (Event::Click { target: NodeId::from_key("pay") })
            && let Some(offer) = self.offers.0.get()
        {
            offer.press.send(());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let offer = context.select(&self.offers.0, Clone::clone);
        let button = offer.map(|offer| Node::button("pay", offer.label).disabled(!offer.enabled));
        let sale = context.child_with_props("sale", self.offers.clone(), Sale::new);
        Node::column("counter", [Node::row("bar", button), sale])
    }
});

#[test]
fn a_button_said_as_data_in_a_store_is_pressed_once() -> Result<(), &'static str> {
    assert_eq!(pressed_twice(ComponentTree::new(Counter::default()))?, ONCE);
    Ok(())
}

// ---- the button itself, in a preference

#[derive(Default)]
struct Pay {
    paid: u32,
}
component!(Pay, (), {
    fn update(&mut self, event: Event) {
        // Not left to the button: the bar may show it as it was.
        if matches!(event, Event::Click { .. }) && self.paid == 0 {
            self.paid += 1;
        }
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(self.paid.into())
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::button("pay", "Pay").disabled(self.paid > 0)
    }
});

#[derive(Default)]
struct Screen;
component!(Screen, (), {
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let pay = context.child::<Pay>("pay");
        context.prefer(&BUTTONS, Bar(vec![pay]));
        Node::label("screen", "Your order")
    }
});

#[derive(Default)]
struct Shell;
component!(Shell, (), {
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let buttons = context.preference(&BUTTONS).map(|bar| bar.0).unwrap_or_default();
        Node::column("shell", [Node::row("bar", buttons), context.child::<Screen>("screen")])
    }
});

#[test]
fn a_button_that_goes_up_itself_is_paid_once_by_its_handler() -> Result<(), &'static str> {
    // That the second press gets there, and that the bar shows the button as
    // it was, is what a handler has to expect, and is not asserted.
    assert_eq!(pressed_twice(ComponentTree::new(Shell))?.paid, 1);
    Ok(())
}
