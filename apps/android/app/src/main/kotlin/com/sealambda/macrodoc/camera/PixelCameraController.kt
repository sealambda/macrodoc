// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.camera

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.graphics.Rect
import android.hardware.HardwareBuffer
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureFailure
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.Image
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.os.VibratorManager
import android.util.Log
import android.util.Size
import android.view.Surface
import androidx.core.content.ContextCompat
import com.sealambda.macrodoc.NativeFrameBridge
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs

/**
 * Pixel Android 17 (API 37) zero-copy Camera2, IMU shutter gate, ART heap guard & PWLE haptics
 * controller:
 * - CameraManager.openCamera + CameraCaptureSession with preview Surface + ImageReader(maxImages <=
 *   2).
 * - SENSOR_PIXEL_MODE_MAXIMUM_RESOLUTION + EDGE_MODE_OFF + 1.5x center ROI single-pose ISP NV12
 *   still capture.
 * - Post-OIS shutter gate (||omega_xy|| < 0.08 rad/s, ||d_omega_xy|| < 1.5 rad/s^2) is latched in
 *   Rust (`auto_shutter_green`); Kotlin only adds the 450 ms dwell.
 * - Kotlin ART managed heap guard <= 48 MiB (0 B ByteArray pixels ever copied).
 * - Wide-band PWLE haptics via VibrationEffect.BasicEnvelopeBuilder ending strictly at 0.0f
 *   amplitude.
 */
class PixelCameraController(
    private val context: Context,
    private val enginePtr: Long,
) : SensorEventListener {

    data class RoiRect(
        val x: Int,
        val y: Int,
        val width: Int,
        val height: Int,
    )

    companion object {
        private const val TAG = "PixelCameraController"
        const val AUTO_SHUTTER_DWELL_MS: Long = 450L
        /** 200 Hz, matching iOS; faster needs the HIGH_SAMPLING_RATE_SENSORS permission. */
        private const val GYRO_PERIOD_US: Int = 5_000
        const val ROI_SCALE_NUM: Int = 2
        const val ROI_SCALE_DEN: Int = 3 // 1 / 1.5 = 2/3 of full sensor dimensions
        const val MESH_FLOAT_COUNT: Int = 16 * 12 * 2

        fun computeCenter15xRoi(sensorWidth: Int, sensorHeight: Int): RoiRect {
            val alignedW = ((sensorWidth * ROI_SCALE_NUM) / ROI_SCALE_DEN) and -2
            val alignedH = ((sensorHeight * ROI_SCALE_NUM) / ROI_SCALE_DEN) and -2
            val x = ((sensorWidth - alignedW) / 2) and -2
            val y = ((sensorHeight - alignedH) / 2) and -2
            return RoiRect(
                x = x.coerceAtLeast(0),
                y = y.coerceAtLeast(0),
                width = alignedW.coerceAtLeast(2),
                height = alignedH.coerceAtLeast(2),
            )
        }

        /**
         * Resolves the frame crop rectangle passed to native FFI without double-cropping. When
         * `CaptureRequest.SCALER_CROP_REGION` already crops ISP YUV output to the 1.5x center ROI
         * (`scalerCropApplied = true`), pass `(0, 0, width, height)` so we do not apply a second
         * 1.5x crop (2.25x total).
         */
        fun resolveStillFrameCropRect(
            imageWidth: Int,
            imageHeight: Int,
            scalerCropApplied: Boolean,
        ): RoiRect {
            val w = (imageWidth and -2).coerceAtLeast(2)
            val h = (imageHeight and -2).coerceAtLeast(2)
            return if (scalerCropApplied) {
                RoiRect(x = 0, y = 0, width = w, height = h)
            } else {
                computeCenter15xRoi(w, h)
            }
        }

        /**
         * Pure-JVM dimension selector matching the 1.5x center ROI without forcing the Camera2 ISP
         * to upscale cropped pixels back to full 50 MP (`8160x6144`, ~75 MiB/buffer).
         */
        fun pickStillRoiDimensions(
            availableSizes: List<Pair<Int, Int>>,
            roi: RoiRect,
        ): Pair<Int, Int>? {
            if (availableSizes.isEmpty()) return null
            val targetPixels = roi.width.toLong() * roi.height.toLong()
            val bounded = availableSizes.filter { (w, h) -> w <= roi.width && h <= roi.height }
            if (bounded.isNotEmpty()) {
                return bounded.maxByOrNull { (w, h) -> w.toLong() * h.toLong() }
            }
            return availableSizes.minByOrNull { (w, h) ->
                abs(w.toLong() * h.toLong() - targetPixels)
            }
        }

        fun pickStillRoiSize(availableSizes: List<Size>, roi: RoiRect): Size? =
            pickStillRoiDimensions(availableSizes.map { it.width to it.height }, roi)?.let { (w, h)
                ->
                Size(w, h)
            }
    }

    data class HudState(
        val docConfidence: Float = 0f,
        val focusMtfCenter: Float = 0f,
        val focusMtfCornerRatio: Float = 0f,
        val glareClippedRatio: Float = 0f,
        val shadowRangeRatio: Float = 0f,
        val postOisOmegaRadS: Float = 0f,
        val angularAccelRadS2: Float = 0f,
        val tiltDeg: Float = 0f,
        val autoShutterGreen: Boolean = false,
        val twoPageBookDetected: Boolean = false,
        val thumbTouchesInkMoat: Boolean = false,
        val marginThumbWarning: Boolean = false,
        val waitingForNextPage: Boolean = false,
        val autoShutterDwellProgress: Float = 0f,
        val meshVerticesUv: FloatArray = FloatArray(0),
        val cameraActive: Boolean = false,
        val cameraError: String? = null,
    ) {
        private fun scalarsEqual(other: HudState): Boolean =
            docConfidence == other.docConfidence &&
                focusMtfCenter == other.focusMtfCenter &&
                focusMtfCornerRatio == other.focusMtfCornerRatio &&
                glareClippedRatio == other.glareClippedRatio &&
                shadowRangeRatio == other.shadowRangeRatio &&
                postOisOmegaRadS == other.postOisOmegaRadS &&
                angularAccelRadS2 == other.angularAccelRadS2 &&
                tiltDeg == other.tiltDeg

        private fun flagsAndStatusEqual(other: HudState): Boolean =
            autoShutterGreen == other.autoShutterGreen &&
                twoPageBookDetected == other.twoPageBookDetected &&
                thumbTouchesInkMoat == other.thumbTouchesInkMoat &&
                marginThumbWarning == other.marginThumbWarning &&
                waitingForNextPage == other.waitingForNextPage &&
                autoShutterDwellProgress == other.autoShutterDwellProgress &&
                cameraActive == other.cameraActive &&
                cameraError == other.cameraError

        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is HudState) return false
            return scalarsEqual(other) &&
                flagsAndStatusEqual(other) &&
                meshVerticesUv.contentEquals(other.meshVerticesUv)
        }

        override fun hashCode(): Int {
            var result = docConfidence.hashCode()
            result = 31 * result + focusMtfCenter.hashCode()
            result = 31 * result + postOisOmegaRadS.hashCode()
            result = 31 * result + autoShutterGreen.hashCode()
            result = 31 * result + marginThumbWarning.hashCode()
            result = 31 * result + waitingForNextPage.hashCode()
            result = 31 * result + autoShutterDwellProgress.hashCode()
            result = 31 * result + meshVerticesUv.contentHashCode()
            result = 31 * result + cameraActive.hashCode()
            result = 31 * result + (cameraError?.hashCode() ?: 0)
            return result
        }
    }

    private val cameraManager: CameraManager? = context.getSystemService(CameraManager::class.java)
    private val sensorManager: SensorManager? = context.getSystemService(SensorManager::class.java)
    private val vibratorManager: VibratorManager? =
        context.getSystemService(VibratorManager::class.java)

    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var cameraExecutor: Executor? = null

    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var previewSurface: Surface? = null
    private var viewfinderReader: ImageReader? = null
    private var stillReader: ImageReader? = null

    private var sensorProfile: CameraSensorProfile = CameraSensorProfile()
    private var latestFocalLengthMm: Float = 6.7f

    @Volatile private var latestFocalPx: Float = 3200f
    @Volatile private var latestExposureS: Float = 1f / 120f
    @Volatile private var latestWorkingDistMm: Float = 320f
    @Volatile private var autoShutterEnabledFlag: Boolean = true
    @Volatile private var activeBatchSessionId: Long = 1L

    private val captureInFlight = AtomicBoolean(false)
    private var pendingCaptureCallback: ((Result<Long>) -> Unit)? = null

    var onHudUpdated: ((HudState) -> Unit)? = null
    var onAutoShutterCaptured: ((Result<Long>) -> Unit)? = null

    private var latestGravity = floatArrayOf(0f, 0f, 9.81f)
    private var greenGateStartMs: Long = 0L

    @Volatile
    var lastHudState: HudState = HudState()
        private set

    fun setAutoShutterConfig(enabled: Boolean, batchSessionId: Long) {
        autoShutterEnabledFlag = enabled
        activeBatchSessionId = batchSessionId
    }

    fun startImu() {
        sensorManager?.getDefaultSensor(Sensor.TYPE_GYROSCOPE)?.let { gyro ->
            sensorManager.registerListener(this, gyro, GYRO_PERIOD_US)
        }
        sensorManager?.getDefaultSensor(Sensor.TYPE_GRAVITY)?.let { grav ->
            sensorManager.registerListener(this, grav, SensorManager.SENSOR_DELAY_GAME)
        }
    }

    fun stopImu() {
        sensorManager?.unregisterListener(this)
    }

    fun hasCameraPermission(): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED

    fun attachPreviewSurface(surface: Surface) {
        previewSurface = surface
        if (hasCameraPermission()) {
            openCameraIfReady()
        } else {
            publishCameraStatus(
                active = false,
                error = "Camera permission required to start viewfinder.",
            )
        }
    }

    fun detachPreviewSurface() {
        previewSurface = null
        closeCamera()
    }

    @SuppressLint("MissingPermission")
    fun openCameraIfReady() {
        if (!hasCameraPermission()) {
            publishCameraStatus(
                active = false,
                error = "Camera permission required to start viewfinder.",
            )
            return
        }
        if (previewSurface?.isValid != true || (cameraDevice != null && captureSession != null)) {
            return
        }
        val mgr =
            cameraManager
                ?: run {
                    publishCameraStatus(
                        active = false,
                        error = "CameraManager unavailable on this device.",
                    )
                    return
                }
        ensureCameraThread()
        val handler = cameraHandler ?: return

        try {
            val camId =
                selectBackCameraId(mgr)
                    ?: run {
                        publishCameraStatus(
                            active = false,
                            error = "No back-facing Camera2 device found.",
                        )
                        return
                    }
            val profile =
                CameraSensorProfile.fromCharacteristics(mgr.getCameraCharacteristics(camId))
            sensorProfile = profile
            latestFocalLengthMm = profile.defaultFocalLengthMm
            latestFocalPx = profile.defaultFocalPx
            mgr.openCamera(camId, buildDeviceStateCallback(handler), handler)
        } catch (se: SecurityException) {
            publishCameraStatus(active = false, error = "Camera permission denied: ${se.message}")
        } catch (cae: CameraAccessException) {
            publishCameraStatus(active = false, error = "CameraAccessException: ${cae.message}")
        } catch (t: Throwable) {
            publishCameraStatus(
                active = false,
                error = "Camera init failed: ${t.message ?: t.javaClass.simpleName}",
            )
        }
    }

    private fun buildDeviceStateCallback(handler: Handler): CameraDevice.StateCallback =
        object : CameraDevice.StateCallback() {
            override fun onOpened(camera: CameraDevice) {
                cameraDevice = camera
                createCameraSession(camera, handler)
            }

            override fun onDisconnected(camera: CameraDevice) {
                camera.close()
                clearClosedCamera(camera)
                publishCameraStatus(active = false, error = "Camera disconnected.")
            }

            override fun onError(camera: CameraDevice, error: Int) {
                camera.close()
                clearClosedCamera(camera)
                publishCameraStatus(active = false, error = "Camera2 error code $error.")
            }
        }

    private fun clearClosedCamera(camera: CameraDevice) {
        if (cameraDevice === camera) {
            cameraDevice = null
            captureSession = null
        }
    }

    fun closeCamera() {
        captureInFlight.set(false)
        pendingCaptureCallback?.invoke(
            Result.failure(IllegalStateException("Camera closed before capture completed."))
        )
        pendingCaptureCallback = null

        closeQuietly(captureSession, "captureSession")
        captureSession = null
        closeQuietly(cameraDevice, "cameraDevice")
        cameraDevice = null
        closeQuietly(viewfinderReader, "viewfinderReader")
        viewfinderReader = null
        closeQuietly(stillReader, "stillReader")
        stillReader = null

        cameraThread?.let { thread ->
            thread.quitSafely()
            thread.join()
        }
        cameraThread = null
        cameraHandler = null
        cameraExecutor = null
        publishCameraStatus(active = false, error = lastHudState.cameraError)
    }

    private fun createCameraSession(camera: CameraDevice, handler: Handler) {
        val surface = previewSurface
        if (surface == null || !surface.isValid) {
            publishCameraStatus(active = false, error = "Preview surface invalid.")
            return
        }

        closeQuietly(viewfinderReader, "viewfinderReader")
        closeQuietly(stillReader, "stillReader")

        val vfSize = sensorProfile.viewfinderSize
        val vfReader =
            ImageReader.Builder(vfSize.width, vfSize.height)
                .setMaxImages(2)
                .setImageFormat(ImageFormat.YUV_420_888)
                .setUsage(
                    HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE or HardwareBuffer.USAGE_CPU_READ_OFTEN
                )
                .build()
        vfReader.setOnImageAvailableListener(::onViewfinderImageAvailable, handler)
        viewfinderReader = vfReader

        val stSize = sensorProfile.stillImageSize
        val stReader = createStillImageReader(stSize.width, stSize.height, maxImages = 2)
        stReader.setOnImageAvailableListener(::onStillImageAvailable, handler)
        stillReader = stReader

        val executor =
            cameraExecutor ?: Executor { cmd -> handler.post(cmd) }.also { cameraExecutor = it }
        val outputs =
            listOf(
                OutputConfiguration(surface),
                OutputConfiguration(vfReader.surface),
                OutputConfiguration(stReader.surface),
            )
        val sessionConfig =
            SessionConfiguration(
                SessionConfiguration.SESSION_REGULAR,
                outputs,
                executor,
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (cameraDevice !== camera) {
                            session.close()
                            return
                        }
                        captureSession = session
                        startRepeatingPreview(camera, session, surface, vfReader.surface, handler)
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {
                        publishCameraStatus(
                            active = false,
                            error = "CameraCaptureSession configuration failed.",
                        )
                    }
                },
            )
        try {
            camera.createCaptureSession(sessionConfig)
        } catch (t: Throwable) {
            publishCameraStatus(active = false, error = "createCaptureSession failed: ${t.message}")
        }
    }

    private fun onViewfinderImageAvailable(reader: ImageReader) {
        val img = reader.acquireLatestImage() ?: return
        val vfRoi = RoiRect(0, 0, img.width, img.height)
        val vfFocalPx =
            sensorProfile.resolveOutputFocalPx(
                isMaxResStill = false,
                cropWidthPx =
                    center15xCropRegion(sensorProfile.sensorActiveArray).width().toFloat(),
                outputWidthPx = img.width.toFloat(),
                latestFocalLengthMm = latestFocalLengthMm,
                latestFocalPx = latestFocalPx,
            )
        val shouldTriggerAuto =
            processViewfinderImage(
                image = img,
                roi = vfRoi,
                focalPx = vfFocalPx,
                exposureS = latestExposureS,
                workingDistMm = latestWorkingDistMm,
                autoShutterEnabled = autoShutterEnabledFlag,
            )
        onHudUpdated?.invoke(lastHudState)
        if (shouldTriggerAuto && !captureInFlight.get()) {
            captureStill(activeBatchSessionId) { res -> onAutoShutterCaptured?.invoke(res) }
        }
    }

    private fun onStillImageAvailable(reader: ImageReader) {
        val img = reader.acquireNextImage() ?: return
        val cb = pendingCaptureCallback
        pendingCaptureCallback = null
        captureInFlight.set(false)

        val roi =
            resolveStillFrameCropRect(
                imageWidth = img.width,
                imageHeight = img.height,
                scalerCropApplied = true,
            )
        val isMaxRes = img.width > sensorProfile.sensorActiveArray.width()
        val stillBaseArray =
            if (isMaxRes) sensorProfile.sensorMaxResArray else sensorProfile.sensorActiveArray
        val stillCropRoi = computeCenter15xRoi(stillBaseArray.width(), stillBaseArray.height())
        val stillFocalPx =
            sensorProfile.resolveOutputFocalPx(
                isMaxResStill = isMaxRes,
                cropWidthPx = stillCropRoi.width.toFloat(),
                outputWidthPx = img.width.toFloat(),
                latestFocalLengthMm = latestFocalLengthMm,
                latestFocalPx = latestFocalPx,
            )
        val handle =
            submitStillImage(
                batchSessionId = activeBatchSessionId,
                image = img,
                roi = roi,
                focalPx = stillFocalPx,
                exposureS = latestExposureS,
                workingDistMm = latestWorkingDistMm,
            )
        if (handle > 0L) {
            if (lastHudState.glareClippedRatio > 0.10f || lastHudState.marginThumbWarning) {
                vibratorManager.triggerGlareWarningPwleHaptic()
            } else {
                vibratorManager.triggerShutterPwleHaptic()
            }
            cb?.invoke(Result.success(handle))
        } else {
            if (lastHudState.glareClippedRatio > 0.25f) {
                vibratorManager.triggerGlareWarningPwleHaptic()
            }
            cb?.invoke(
                Result.failure(
                    IllegalStateException("Native still ingest rejected frame (rc=$handle)")
                )
            )
        }
    }

    private fun startRepeatingPreview(
        camera: CameraDevice,
        session: CameraCaptureSession,
        previewTarget: Surface,
        analysisTarget: Surface,
        handler: Handler,
    ) {
        try {
            val req =
                camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                    addTarget(previewTarget)
                    addTarget(analysisTarget)
                    // Frame exactly what the still captures; otherwise page edges are cut off.
                    set(
                        CaptureRequest.SCALER_CROP_REGION,
                        center15xCropRegion(sensorProfile.sensorActiveArray),
                    )
                    set(
                        CaptureRequest.CONTROL_AF_MODE,
                        CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE,
                    )
                    set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                    set(
                        CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE,
                        CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON,
                    )
                }
            session.setRepeatingRequest(
                req.build(),
                object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureCompleted(
                        session: CameraCaptureSession,
                        request: CaptureRequest,
                        result: TotalCaptureResult,
                    ) {
                        updateCaptureTelemetry(result)
                    }
                },
                handler,
            )
            publishCameraStatus(active = true, error = null)
        } catch (t: Throwable) {
            publishCameraStatus(active = false, error = "Preview stream error: ${t.message}")
        }
    }

    private fun updateCaptureTelemetry(result: TotalCaptureResult) {
        result.get(CaptureResult.LENS_FOCAL_LENGTH)?.let { flMm ->
            if (flMm > 0.1f && sensorProfile.sensorPhysicalWidthMm > 0f) {
                latestFocalLengthMm = flMm
                latestFocalPx =
                    (flMm / sensorProfile.sensorPhysicalWidthMm) *
                        sensorProfile.sensorActiveArray.width().toFloat()
            }
        }
        result.get(CaptureResult.SENSOR_EXPOSURE_TIME)?.let { expNs ->
            if (expNs > 0L) {
                latestExposureS = expNs.toFloat() * 1e-9f
            }
        }
        result.get(CaptureResult.LENS_FOCUS_DISTANCE)?.let { diopters ->
            if (diopters > 0.05f) {
                latestWorkingDistMm = 1000f / diopters
            }
        }
    }

    fun captureStill(batchSessionId: Long, onCaptured: (Result<Long>) -> Unit) {
        if (lastHudState.thumbTouchesInkMoat) {
            onCaptured(
                Result.failure(
                    IllegalStateException("Finger overlaps text — move thumb off ink to capture.")
                )
            )
            return
        }
        val cam = cameraDevice
        val session = captureSession
        val stReader = stillReader
        val handler = cameraHandler
        if (cam == null || session == null || stReader == null || handler == null) {
            val msg = lastHudState.cameraError ?: "Camera2 session is not active yet."
            onCaptured(Result.failure(IllegalStateException(msg)))
            return
        }
        if (!captureInFlight.compareAndSet(false, true)) {
            onCaptured(Result.failure(IllegalStateException("Still capture already in flight.")))
            return
        }
        activeBatchSessionId = batchSessionId
        pendingCaptureCallback = onCaptured

        try {
            val builder = cam.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE)
            builder.addTarget(stReader.surface)
            previewSurface?.takeIf { it.isValid }?.let { builder.addTarget(it) }
            configureHighResRequest(builder, sensorProfile.stillCaptureArray())
            session.capture(
                builder.build(),
                object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureFailed(
                        session: CameraCaptureSession,
                        request: CaptureRequest,
                        failure: CaptureFailure,
                    ) {
                        val cb = pendingCaptureCallback
                        pendingCaptureCallback = null
                        captureInFlight.set(false)
                        cb?.invoke(
                            Result.failure(
                                IllegalStateException(
                                    "Camera2 still capture failed: reason=${failure.reason}"
                                )
                            )
                        )
                    }
                },
                handler,
            )
        } catch (t: Throwable) {
            pendingCaptureCallback = null
            captureInFlight.set(false)
            onCaptured(Result.failure(t))
        }
    }

    fun configureHighResRequest(builder: CaptureRequest.Builder, sensorActiveArray: Rect) {
        if (sensorProfile.supportsUltraHighRes) {
            builder.set(
                CaptureRequest.SENSOR_PIXEL_MODE,
                CameraMetadata.SENSOR_PIXEL_MODE_MAXIMUM_RESOLUTION,
            )
        }
        builder.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_OFF)
        builder.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF)

        builder.set(CaptureRequest.SCALER_CROP_REGION, center15xCropRegion(sensorActiveArray))
    }

    private fun center15xCropRegion(sensorArray: Rect): Rect {
        val roi = computeCenter15xRoi(sensorArray.width(), sensorArray.height())
        val left = sensorArray.left + roi.x
        val top = sensorArray.top + roi.y
        return Rect(left, top, left + roi.width, top + roi.height)
    }

    fun createStillImageReader(roiWidth: Int, roiHeight: Int, maxImages: Int = 2): ImageReader {
        val boundedMax = maxImages.coerceIn(1, 2)
        return ImageReader.Builder(roiWidth, roiHeight)
            .setMaxImages(boundedMax)
            .setImageFormat(ImageFormat.YUV_420_888)
            .setUsage(HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE or HardwareBuffer.USAGE_CPU_READ_OFTEN)
            .build()
    }

    fun processViewfinderImage(
        image: Image,
        roi: RoiRect,
        focalPx: Float,
        exposureS: Float,
        workingDistMm: Float,
        autoShutterEnabled: Boolean,
    ): Boolean {
        val hwBuffer =
            image.hardwareBuffer
                ?: run {
                    image.close()
                    return false
                }
        val scalars = FloatArray(8)
        val flags = BooleanArray(5)
        val meshUv = FloatArray(MESH_FLOAT_COUNT)
        return try {
            val rc =
                NativeFrameBridge.analyzeViewfinderHardwareBuffer(
                    enginePtr = enginePtr,
                    hwBuffer = hwBuffer,
                    cropX = roi.x,
                    cropY = roi.y,
                    cropW = roi.width,
                    cropH = roi.height,
                    pixelFormat = NativeFrameBridge.PIXFMT_NV12_FULLRANGE,
                    timestampNs = image.timestamp,
                    focalPx = focalPx,
                    exposureS = exposureS,
                    workingDistMm = workingDistMm,
                    outHudScalars = scalars,
                    outHudFlags = flags,
                    outHudMeshUv = meshUv,
                )
            if (rc != 0) return false

            val green = flags[0]
            val nowMs = SystemClock.elapsedRealtime()
            val progress =
                if (autoShutterEnabled && green) {
                    if (greenGateStartMs == 0L) greenGateStartMs = nowMs
                    ((nowMs - greenGateStartMs).toFloat() / AUTO_SHUTTER_DWELL_MS.toFloat())
                        .coerceIn(0f, 1f)
                } else {
                    greenGateStartMs = 0L
                    0f
                }

            lastHudState =
                lastHudState.copy(
                    docConfidence = scalars[0],
                    focusMtfCenter = scalars[1],
                    focusMtfCornerRatio = scalars[2],
                    glareClippedRatio = scalars[3],
                    shadowRangeRatio = scalars[4],
                    postOisOmegaRadS = scalars[5],
                    angularAccelRadS2 = scalars[6],
                    tiltDeg = scalars[7],
                    autoShutterGreen = green,
                    twoPageBookDetected = flags[1],
                    thumbTouchesInkMoat = flags[2],
                    marginThumbWarning = flags[3],
                    waitingForNextPage = flags[4],
                    autoShutterDwellProgress = progress,
                    meshVerticesUv = meshUv,
                    cameraActive = true,
                    cameraError = null,
                )
            autoShutterEnabled && green && progress >= 1.0f
        } finally {
            hwBuffer.close()
            image.close()
        }
    }

    fun submitStillImage(
        batchSessionId: Long,
        image: Image,
        roi: RoiRect,
        focalPx: Float,
        exposureS: Float,
        workingDistMm: Float,
    ): Long {
        val pixelFormat =
            when (image.format) {
                ImageFormat.YUV_420_888 -> NativeFrameBridge.PIXFMT_NV12_FULLRANGE
                else -> {
                    image.close()
                    return -102L
                }
            }
        val hwBuffer =
            image.hardwareBuffer
                ?: run {
                    image.close()
                    return -103L
                }
        return try {
            NativeFrameBridge.submitStillHardwareBuffer(
                enginePtr = enginePtr,
                batchSessionId = batchSessionId,
                hwBuffer = hwBuffer,
                cropX = roi.x,
                cropY = roi.y,
                cropW = roi.width,
                cropH = roi.height,
                pixelFormat = pixelFormat,
                timestampNs = image.timestamp,
                focalPx = focalPx,
                exposureS = exposureS,
                workingDistMm = workingDistMm,
            )
        } finally {
            hwBuffer.close()
            image.close()
        }
    }

    override fun onSensorChanged(event: SensorEvent) {
        when (event.sensor.type) {
            Sensor.TYPE_GRAVITY -> {
                latestGravity = floatArrayOf(event.values[0], event.values[1], event.values[2])
            }
            Sensor.TYPE_GYROSCOPE -> {
                if (enginePtr != 0L) {
                    NativeFrameBridge.pushImuSample(
                        enginePtr = enginePtr,
                        timestampNs = event.timestamp,
                        gx = event.values[0],
                        gy = event.values[1],
                        gz = event.values[2],
                        ax = latestGravity[0],
                        ay = latestGravity[1],
                        az = latestGravity[2],
                    )
                }
            }
        }
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit

    private fun ensureCameraThread() {
        if (cameraThread == null) {
            val thread = HandlerThread("macrodoc-camera").apply { start() }
            cameraThread = thread
            cameraHandler = Handler(thread.looper)
            cameraExecutor = Executor { cmd -> cameraHandler?.post(cmd) }
        }
    }

    private fun publishCameraStatus(active: Boolean, error: String?) {
        lastHudState = lastHudState.copy(cameraActive = active, cameraError = error)
        onHudUpdated?.invoke(lastHudState)
    }

    private fun closeQuietly(closeable: AutoCloseable?, label: String) {
        if (closeable == null) return
        try {
            closeable.close()
        } catch (t: Throwable) {
            Log.w(TAG, "Ignoring error while closing $label: ${t.message}")
        }
    }
}
