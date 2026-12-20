package com.patrice.remotedebugger;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, qualifiers = "en-rUS")
public class DiagnosticReportTest {
    @Test public void decodesPowerShellResultsWithoutLosingTheOriginalReply() throws Exception {
        var services = new JSONArray().put(Wire.json("DisplayName", "Print Spooler", "Status", 4))
                .put(Wire.json("DisplayName", "Fax", "Status", 1));
        var reply = Wire.json("pid", 123, "exitCode", 0, "stdout", services.toString(), "stderr", "warning");
        String report = DiagnosticReport.summary(RuntimeEnvironment.getApplication(), reply);
        assertTrue(report.contains("1 of 2"));
        assertTrue(report.contains("Print Spooler · Running"));
        assertTrue(report.contains("Fax · Stopped"));
        var raw = new JSONObject(DiagnosticReport.raw(reply));
        assertEquals(services.toString(), raw.getString("stdout"));
        assertEquals("warning", raw.getString("stderr"));
    }

    @Test public void coldSystemSampleOmitsMissingCountersAndReportsAvailableMemoryAndDrives() {
        var system = Wire.json("machine", "PC-LAB", "os", "Windows", "cpuPercentTotalMachine", JSONObject.NULL,
                "physicalMemoryTotalBytes", 8000000000L, "physicalMemoryAvailableBytes", 3000000000L,
                "volumes", new JSONArray().put(Wire.json("name", "C:", "ready", true, "freeBytes", 10000000, "totalBytes", 20000000)));
        String report = DiagnosticReport.summary(RuntimeEnvironment.getApplication(), system);
        assertTrue(report.contains("PC-LAB"));
        assertTrue(report.contains("RAM · 5"));
        assertTrue(report.contains("C: · 10"));
        assertFalse(report.contains("CPU"));
    }
}
