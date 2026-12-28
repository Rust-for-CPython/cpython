import sys
import unittest
from textwrap import dedent

from test import support
from test.support import import_helper
from test.support import threading_helper
from test.support.script_helper import assert_python_failure, assert_python_ok


_testrustapi = import_helper.import_module('_testrustapi')


class ThreadContextTests(unittest.TestCase):
    def test_thread_context(self):
        # Use a fresh interpreter for exact guard counts and Rust panic tests.
        code = 'import _testrustapi; _testrustapi.test_thread_context()'
        assert_python_ok('-c', code)

    def test_nested_callback(self):
        interpreters = import_helper.import_module('concurrent.interpreters')
        current = interpreters.get_current().id

        def callback(outer):
            return _testrustapi.test_thread_callback(
                lambda inner: (outer, inner))

        self.assertEqual(_testrustapi.test_thread_callback(callback),
                         (current, current))

    def test_callback_error(self):
        error = ValueError('from callback')

        def fail(interpreter_id):
            raise error

        with self.assertRaises(ValueError) as caught:
            _testrustapi.test_thread_callback(fail)
        self.assertIs(caught.exception, error)
        # The failed callback must leave the thread ready for another entry.
        obj = object()
        self.assertIs(_testrustapi.test_thread_callback(lambda _: obj), obj)

    @support.nomemtest
    def test_guard_allocation_failure(self):
        code = dedent("""
            from _testcapi import remove_mem_hooks, set_nomemory
            from _testrustapi import test_thread_callback

            # Fail the guard allocation before the callback can run.
            try:
                set_nomemory(0, 1)
                test_thread_callback(int)
            except MemoryError:
                pass
            else:
                raise AssertionError("guard allocation should have failed")
            finally:
                remove_mem_hooks()

            print(test_thread_callback(int))
        """)
        _, out, _ = assert_python_ok('-c', code)
        self.assertEqual(out.strip(), b'0')

    def test_subinterpreter(self):
        interpreters = import_helper.import_module('concurrent.interpreters')
        interp = interpreters.create()
        self.addCleanup(interp.close)
        # Keep the main interpreter's context suspended across the switch.
        result = _testrustapi.test_thread_callback(
            lambda _: interp.call(_testrustapi.test_thread_callback, int))
        self.assertEqual(result, interp.id)

    def test_subinterpreter_finalization(self):
        import_helper.import_module('concurrent.interpreters')
        code = dedent("""
            from concurrent import interpreters

            interp = interpreters.create()
            print(interp.id, flush=True)
            interp.exec(
                "import _testrustapi; _testrustapi.test_register_cleanup()"
            )
            interp.close()
        """)
        _, out, _ = assert_python_ok('-c', code)
        interp_id, cleanup = out.splitlines()
        self.assertEqual(cleanup, b'cleanup ' + interp_id)

    def test_finalization(self):
        # Python atexit callbacks run before sys.is_finalizing() becomes true.
        code = dedent("""
            import sys
            from _testrustapi import test_register_cleanup
            from _testrustapi import test_thread_callback

            class AtExit:
                run = test_thread_callback
                is_finalizing = sys.is_finalizing

                def __del__(self):
                    print(self.run(lambda _: self.is_finalizing()), flush=True)

            ref = AtExit()
            test_register_cleanup()
        """)
        _, out, _ = assert_python_ok('-c', code)
        self.assertCountEqual(out.splitlines(), [b'True', b'cleanup 0'])

    def test_with_current_after_cleanup(self):
        # The finalizer is still attached when it releases sys.__dict__,
        # but it is too late to give a callback a ThreadContext.
        code = 'import _testrustapi; _testrustapi.test_register_late_entry()'
        _, out, _ = assert_python_ok('-S', '-c', code)
        self.assertEqual(out.splitlines(), [b'entry denied'])

    @support.requires_fork()
    @unittest.skipUnless(sys.platform == 'linux', 'requires Linux')
    def test_fork(self):
        # The child must be able to clear the vanished worker's protected
        # state. Exit before finalization waits on inherited PEP 788 guards.
        code = dedent("""
            import os
            import threading
            import warnings
            from _testrustapi import test_thread_callback
            from test import support
            from test.support import threading_helper

            ready = threading.Event()
            resume = threading.Event()

            def wait(_):
                ready.set()
                resume.wait()

            def fork(_):
                with warnings.catch_warnings():
                    warnings.simplefilter('ignore', DeprecationWarning)
                    pid = os.fork()
                if pid == 0:
                    os._exit(0)
                support.wait_process(pid, exitcode=0)

            worker = threading.Thread(target=test_thread_callback,
                                      args=(wait,))
            with threading_helper.start_threads([worker], unlock=resume.set):
                if not ready.wait(support.SHORT_TIMEOUT):
                    raise AssertionError("worker did not enter Rust")
                test_thread_callback(fork)
        """)
        assert_python_ok('-c', code)

    def test_forbidden_transitions(self):
        cases = {
            'nested': b'cannot enter Rust while a ThreadContext is available',
            'detach': b'cannot detach while a Rust ThreadContext is available',
            'pending': (b'cannot run pending calls while a Rust ThreadContext '
                        b'is available'),
            'clear': b'thread state protected by Rust',
            'delete': b'thread state protected by Rust',
            'restore': b'ThreadContext was not restored',
            'gil': b'ThreadContext requires the GIL',
            'resume-twice': b'invalid Rust ThreadContext transition',
            'release-lock': (b'cannot release the GIL from a Rust callback '
                             b'without first suspending its ThreadContext'),
            'wrong-state': b'ThreadContext was not restored',
            'clear-outer': b'thread state protected by Rust',
        }
        for case, message in cases.items():
            with self.subTest(case=case):
                code = dedent(f"""
                    import _testrustapi
                    from test import support

                    with support.SuppressCrashReport():
                        _testrustapi.test_forbidden_transition({case!r})
                """)
                args = []
                if case in ('gil', 'release-lock') and support.Py_GIL_DISABLED:
                    args = ['-X', 'gil=1']
                _, _, err = assert_python_failure(*args, '-c', code)
                self.assertIn(b'Fatal Python error:', err)
                self.assertIn(message, err)


class MutexTests(unittest.TestCase):
    def test_semantics(self):
        _testrustapi.test_mutex_semantics()

    @threading_helper.requires_working_threading()
    def test_contention_with_gc(self):
        # Waiters detach while blocked, so a holder that detaches or needs a
        # stop-the-world pause (gc.collect) must never deadlock with them.
        import gc
        import threading

        nthreads, iterations = 8, 200
        start = _testrustapi.test_mutex_increment()
        done = threading.Event()

        def work():
            for _ in range(iterations):
                _testrustapi.test_mutex_increment()

        def collect():
            while not done.is_set():
                gc.collect()

        collector = threading.Thread(target=collect)
        collector.start()
        try:
            workers = [threading.Thread(target=work) for _ in range(nthreads)]
            with threading_helper.start_threads(workers):
                pass
        finally:
            done.set()
            collector.join()
        self.assertEqual(_testrustapi.test_mutex_increment(),
                         start + nthreads * iterations + 1)


if __name__ == '__main__':
    unittest.main()
