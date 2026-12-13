package com.oxideplay.client.data

import org.junit.Assert.assertEquals
import org.junit.Test

class DisplayScalingHelperTest {
    @Test
    fun bestResolutionPreservesPhoneAndTabletAspects() {
        assertEquals(1920 to 1080, DisplayScalingHelper.computeBestResolution(1920, 1080))
        assertEquals(2400 to 1080, DisplayScalingHelper.computeBestResolution(1080, 2400))
        assertEquals(1728 to 1080, DisplayScalingHelper.computeBestResolution(2560, 1600))
        assertEquals(1280 to 720, DisplayScalingHelper.computeBestResolution(1280, 720))
    }

    @Test
    fun scalePercentKeepsEvenDimensions() {
        assertEquals(1440 to 810, DisplayScalingHelper.applyScalePercent(1920, 1080, 75))
        assertEquals(960 to 540, DisplayScalingHelper.applyScalePercent(1920, 1080, 50))
        assertEquals(0 to 0, DisplayScalingHelper.applyScalePercent(0, 0, 75))
    }

    @Test
    fun fitViewportCentersAndMapsNormalizedEdges() {
        val vp = DisplayScalingHelper.computeViewportRect(
            containerW = 2400f,
            containerH = 1080f,
            videoW = 1920,
            videoH = 1080,
            scaleMode = ScaleMode.FIT,
        )
        assertEquals(240f, vp.left, 0.5f)
        assertEquals(1920f, vp.width, 0.5f)
        assertEquals(1080f, vp.height, 0.5f)
        assertEquals(0 to 0, DisplayScalingHelper.viewToNormalized(240f, 0f, vp))
        assertEquals(65535 to 65535, DisplayScalingHelper.viewToNormalized(2160f, 1080f, vp))
    }
}
