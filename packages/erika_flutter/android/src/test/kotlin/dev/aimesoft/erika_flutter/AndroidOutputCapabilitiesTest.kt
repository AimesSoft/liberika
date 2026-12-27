package dev.aimesoft.erika_flutter

import android.view.Display.HdrCapabilities
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidOutputCapabilitiesTest {
    @Test
    fun autoRequiresAnEnabledHdr10Signal() {
        val alternatives = intArrayOf(HdrCapabilities.HDR_TYPE_HLG, HdrCapabilities.HDR_TYPE_DOLBY_VISION)
        val supported = alternatives + HdrCapabilities.HDR_TYPE_HDR10
        assertTrue(androidDisplaySupportsSignal(OUTPUT_MODE_AUTO, true, supported))
        assertFalse(androidDisplaySupportsSignal(OUTPUT_MODE_AUTO, false, supported))
        assertFalse(androidDisplaySupportsSignal(OUTPUT_MODE_AUTO, true, alternatives))
        assertFalse(androidDisplaySupportsSignal(OUTPUT_MODE_AUTO, true, null))
        assertTrue(androidDisplaySupportsSignal(OUTPUT_MODE_EXTENDED_LINEAR, true, alternatives))
        assertFalse(androidDisplaySupportsSignal(OUTPUT_MODE_SDR, true, supported))
    }

    @Test
    fun onlyOpaqueAutoUsesTheHdr10Surface() {
        assertEquals(0, androidVideoSurfaceMode(0, 0))
        assertEquals(0, androidVideoSurfaceMode(1, 0))
        assertEquals(2, androidVideoSurfaceMode(2, 0))
        assertEquals(3, androidVideoSurfaceMode(3, 0))
        assertEquals(0, androidVideoSurfaceMode(3, 1))
        val decision = androidOutputCapabilityDecision(
            hdrRequested = false,
            sdkInt = 35,
            displayHdrSupported = true,
            directComposition = false,
            requiresOpaqueFallback = true,
        )
        assertFalse(decision.signalEligible)
        assertEquals(OUTPUT_FALLBACK_HDR10_OPAQUE_SURFACE_REQUIRED, decision.fallbackReason)
    }

    @Test
    fun sdrDoesNotReportAnOutputFallback() {
        val decision = androidOutputCapabilityDecision(
            hdrRequested = false,
            sdkInt = 26,
            displayHdrSupported = false,
            directComposition = false,
        )

        assertFalse(decision.signalEligible)
        assertEquals(OUTPUT_FALLBACK_NONE, decision.fallbackReason)
    }

    @Test
    fun apiBelow28ReportsMissingNativeWindowDataspaceApi() {
        val decision = androidOutputCapabilityDecision(
            hdrRequested = true,
            sdkInt = 27,
            displayHdrSupported = true,
            directComposition = true,
        )

        assertFalse(decision.signalEligible)
        assertEquals(
            OUTPUT_FALLBACK_NATIVE_WINDOW_DATASPACE_API_UNAVAILABLE,
            decision.fallbackReason,
        )
    }

    @Test
    fun nonHdrDisplayReportsDisplayCapabilityFailure() {
        val decision = androidOutputCapabilityDecision(
            hdrRequested = true,
            sdkInt = 35,
            displayHdrSupported = false,
            directComposition = true,
        )

        assertFalse(decision.signalEligible)
        assertEquals(OUTPUT_FALLBACK_DISPLAY_HDR_UNSUPPORTED, decision.fallbackReason)
    }

    @Test
    fun textureCompositionReportsHybridCompositionRequirement() {
        val decision = androidOutputCapabilityDecision(
            hdrRequested = true,
            sdkInt = 35,
            displayHdrSupported = true,
            directComposition = false,
        )

        assertTrue(decision.signalEligible)
        assertEquals(
            OUTPUT_FALLBACK_HYBRID_COMPOSITION_REQUIRED,
            decision.fallbackReason,
        )
    }

    @Test
    fun hdrSurfaceViewOnSupportedDisplayIsEligible() {
        val decision = androidOutputCapabilityDecision(
            hdrRequested = true,
            sdkInt = 35,
            displayHdrSupported = true,
            directComposition = true,
        )

        assertTrue(decision.signalEligible)
        assertEquals(OUTPUT_FALLBACK_NONE, decision.fallbackReason)
    }

    @Test
    fun everyStableReasonHasTheAbiLabel() {
        assertEquals("none", androidOutputFallbackReasonLabel(0))
        assertEquals("display_hdr_unsupported", androidOutputFallbackReasonLabel(1))
        assertEquals("hybrid_composition_required", androidOutputFallbackReasonLabel(2))
        assertEquals("wgpu_backend_not_vulkan", androidOutputFallbackReasonLabel(3))
        assertEquals(
            "rgba16float_surface_format_unavailable",
            androidOutputFallbackReasonLabel(4),
        )
        assertEquals(
            "native_window_dataspace_api_unavailable",
            androidOutputFallbackReasonLabel(5),
        )
        assertEquals(
            "scrgb_dataspace_verification_failed",
            androidOutputFallbackReasonLabel(6),
        )
        assertEquals("surface_configure_failed", androidOutputFallbackReasonLabel(7))
        assertEquals("legacy_apple_edr_unsupported", androidOutputFallbackReasonLabel(8))
        assertEquals("hdr10_surface_format_unavailable", androidOutputFallbackReasonLabel(9))
        assertEquals("bt2020_pq_dataspace_verification_failed", androidOutputFallbackReasonLabel(10))
        assertEquals("hdr10_opaque_surface_required", androidOutputFallbackReasonLabel(11))
        assertEquals("unknown(99)", androidOutputFallbackReasonLabel(99))
    }

    @Test
    fun desiredHdrHeadroomAcceptsAutoOrApi35RangeOnly() {
        assertEquals(0f, androidDesiredHdrHeadroom(null))
        assertEquals(0f, androidDesiredHdrHeadroom(Float.NaN))
        assertEquals(0f, androidDesiredHdrHeadroom(0f))
        assertEquals(0f, androidDesiredHdrHeadroom(0.5f))
        assertEquals(1f, androidDesiredHdrHeadroom(1f))
        assertEquals(4f, androidDesiredHdrHeadroom(4f))
        assertEquals(10_000f, androidDesiredHdrHeadroom(10_000f))
        assertEquals(0f, androidDesiredHdrHeadroom(10_001f))
    }

    @Test
    fun hdrRatioMustBeAvailableFiniteAndAtLeastOne() {
        assertEquals(
            AndroidHdrHeadroomState(1f, false),
            androidHdrHeadroomState(ratioAvailable = false, ratio = 4f),
        )
        assertEquals(
            AndroidHdrHeadroomState(1f, false),
            androidHdrHeadroomState(ratioAvailable = true, ratio = Float.NaN),
        )
        assertEquals(
            AndroidHdrHeadroomState(1f, false),
            androidHdrHeadroomState(ratioAvailable = true, ratio = 0.5f),
        )
        assertEquals(
            AndroidHdrHeadroomState(3.25f, true),
            androidHdrHeadroomState(ratioAvailable = true, ratio = 3.25f),
        )
    }
}
