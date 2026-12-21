import unittest
from textwrap import dedent

from test import support
from test.support import import_helper
from test.support.script_helper import assert_python_ok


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


if __name__ == '__main__':
    unittest.main()
