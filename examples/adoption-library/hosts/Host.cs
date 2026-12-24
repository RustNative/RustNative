// A C# host: an existing .NET application adopting a Rust Native model
// through the generated bindings (`rustnative bindgen counter.ril --lang csharp`).
// Exits 0 when every expectation holds.
using System;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using Counter.Interop;

public static class Host
{
    private const int InvalidHandle = 3;

    [DllImport("counter", CallingConvention = CallingConvention.Cdecl)]
    private static extern int rn_counter_Counter_free(ulong handle);

    [DllImport("counter", CallingConvention = CallingConvention.Cdecl)]
    private static extern int rn_counter_Counter_increment(ulong handle, out uint count);

    private static void Expect(bool condition, string what)
    {
        if (!condition) throw new Exception("failed: " + what);
    }

    // A counter, with a handler, that nothing disposes or reaches once this
    // returns; returns its handle, read from the wrapper.
    [MethodImpl(MethodImplOptions.NoInlining)]
    private static ulong Abandon()
    {
        Counter.Interop.Counter counter = new Counter.Interop.Counter(1);
        counter.OnChanged(count => { });
        counter.Increment();
        FieldInfo handle = typeof(Counter.Interop.Counter).GetField("rn_handle", BindingFlags.NonPublic | BindingFlags.Instance);
        return (ulong)handle.GetValue(counter);
    }

    public static int Main()
    {
        try
        {
            int changes = 0;
            uint last = 0;
            using (Counter.Interop.Counter counter = new Counter.Interop.Counter(40))
            {
                counter.OnChanged(count => { changes++; last = count; });
                counter.Increment();
                Expect(counter.Increment() == 42, "the count is 42");
                Expect(changes == 2 && last == 42, "changed was raised twice");
                counter.Rename("Zählwerk");
                Expect(counter.Label() == "Zählwerk: 42", "the label round-trips UTF-8: " + counter.Label());
                try
                {
                    counter.Rename(null);
                    Expect(false, "a null name is refused");
                }
                catch (ArgumentNullException)
                {
                }
            }
            // L5-F20: a forgotten Dispose. The garbage collector finalizes the
            // wrapper on its finalizer thread, which frees the owner-thread
            // instance: the handle ends at once, and this thread, its owner,
            // drops the instance at its next call into the library.
            ulong abandoned = Abandon();
            GC.Collect();
            GC.WaitForPendingFinalizers();
            uint ignored;
            Expect(rn_counter_Counter_increment(abandoned, out ignored) == InvalidHandle, "the finalizer freed the abandoned counter");
            Expect(rn_counter_Counter_free(abandoned) == InvalidHandle, "its handle stays ended");
            using (Counter.Interop.Counter after = new Counter.Interop.Counter(7))
            {
                Expect(after.Increment() == 8, "the library works after a finalizer's free");
            }
            Console.WriteLine("ok");
            return 0;
        }
        catch (Exception error)
        {
            Console.Error.WriteLine(error.Message);
            return 1;
        }
    }
}
