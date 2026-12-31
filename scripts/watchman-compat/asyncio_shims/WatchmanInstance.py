# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Watchman's asyncio tests run `import WatchmanInstance`, but that module is in the
# `watchman.integration.lib` package, so the import fails. `scripts/watchman-compat.sh` copies this
# shim into a directory on the tests' Python path.
# </llm-prose>

from watchman.integration.lib import WatchmanInstance


class Instance(WatchmanInstance.Instance):
    # <llm-prose>
    # `getSockPath` in Watchman's test library returns a `SockPath` object, but the asyncio tests
    # pass the result to the `pywatchman_aio` client, which needs the path of a Unix socket.
    # </llm-prose>
    def getSockPath(self):
        return self.getUnixSockPath()


_shared = None


# <llm-prose>
# We can't use the test library's `getSharedInstance`, because it creates the library's `Instance`
# instead of our subclass.
# </llm-prose>
def getSharedInstance():
    global _shared
    if _shared is None:
        _shared = Instance()
        _shared.start()
    return _shared
