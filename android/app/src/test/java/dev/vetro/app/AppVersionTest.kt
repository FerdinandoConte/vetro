package dev.vetro.app

import dev.vetro.version.AppVersion
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** The version rule of the build (android/buildSrc): Android refuses an update with a lower versionCode. */
class AppVersionTest {
    @Test fun codesRiseWithEveryRelease() {
        val rising = listOf(
            "0.0.0", "0.0.1-pre1", "0.0.1", "0.1.0-pre1", "0.1.0-pre2", "0.1.0-pre998", "0.1.0",
            "0.1.1-pre1", "0.99.99", "1.0.0-pre1", "1.0.0", "209.99.99",
        )
        val codes = rising.map { AppVersion.versionCode(it) }
        assertEquals(codes.sorted().distinct(), codes)
        assertEquals(1, codes.first())
        assertEquals(100_001, AppVersion.versionCode("0.1.0-pre1"))
        assertEquals(2_099_999_999, codes.last())
    }

    @Test fun malformedVersionsAreRefused() {
        val bad = listOf(
            "", "1.0", "0.1.0-pre", "0.1.0-pre0", "0.1.0-pre999", "0.1.0-rc1", "0.100.0", "210.0.0", "0.0.0-pre1",
        )
        for (v in bad) {
            val e = assertThrows(v, IllegalArgumentException::class.java) { AppVersion.versionCode(v) }
            assertTrue(e.message!!.contains("\"$v\""))
        }
    }

    @Test fun onlyTheWorkspaceVersionIsRead() {
        val toml = "[workspace.package]\r\nauthors = [\"x\"]\r\nversion = \"0.1.0-pre1\"\r\n" +
            "[workspace.dependencies.a]\r\nversion = \"9.9.9\"\r\n"
        assertEquals("0.1.0-pre1", AppVersion.workspaceVersion(toml))
        assertThrows(IllegalArgumentException::class.java) {
            AppVersion.workspaceVersion("[package]\nversion = \"1.0.0\"\n")
        }
    }
}
