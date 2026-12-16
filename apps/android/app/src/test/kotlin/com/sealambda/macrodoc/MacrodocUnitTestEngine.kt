// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import org.junit.platform.commons.support.ReflectionSupport
import org.junit.platform.engine.EngineDiscoveryRequest
import org.junit.platform.engine.ExecutionRequest
import org.junit.platform.engine.TestDescriptor
import org.junit.platform.engine.TestEngine
import org.junit.platform.engine.TestExecutionResult
import org.junit.platform.engine.UniqueId
import org.junit.platform.engine.discovery.ClassSelector
import org.junit.platform.engine.discovery.PackageSelector
import org.junit.platform.engine.support.descriptor.AbstractTestDescriptor
import org.junit.platform.engine.support.descriptor.ClassSource
import org.junit.platform.engine.support.descriptor.EngineDescriptor
import org.junit.platform.engine.support.descriptor.MethodSource

@Target(AnnotationTarget.FUNCTION)
@Retention(AnnotationRetention.RUNTIME)
annotation class MacrodocTest

class MacrodocUnitTestEngine : TestEngine {
    override fun getId(): String = "macrodoc-unit"

    private class MethodTestDescriptor(
        uniqueId: UniqueId,
        val testClass: Class<*>,
        val methodName: String,
    ) :
        AbstractTestDescriptor(
            uniqueId,
            "${testClass.simpleName}.$methodName",
            MethodSource.from(testClass.name, methodName),
        ) {
        override fun getType(): TestDescriptor.Type = TestDescriptor.Type.TEST
    }

    private class ClassTestDescriptor(
        uniqueId: UniqueId,
        testClass: Class<*>,
    ) :
        AbstractTestDescriptor(
            uniqueId,
            testClass.simpleName,
            ClassSource.from(testClass),
        ) {
        override fun getType(): TestDescriptor.Type = TestDescriptor.Type.CONTAINER
    }

    override fun discover(
        discoveryRequest: EngineDiscoveryRequest,
        uniqueId: UniqueId,
    ): TestDescriptor {
        val root = EngineDescriptor(uniqueId, "Macrodoc Unit Tests")
        val candidateClasses = linkedSetOf<Class<*>>()

        discoveryRequest.getSelectorsByType(ClassSelector::class.java).forEach { sel ->
            candidateClasses.add(sel.getJavaClass())
        }
        val pkgSelectors = discoveryRequest.getSelectorsByType(PackageSelector::class.java)
        if (pkgSelectors.isNotEmpty() || candidateClasses.isEmpty()) {
            val packages =
                if (pkgSelectors.isNotEmpty()) {
                    pkgSelectors.map { it.packageName }
                } else {
                    listOf("com.sealambda.macrodoc")
                }
            for (pkg in packages) {
                candidateClasses.addAll(
                    ReflectionSupport.findAllClassesInPackage(
                        pkg,
                        { clazz ->
                            clazz.declaredMethods.any {
                                it.isAnnotationPresent(MacrodocTest::class.java)
                            }
                        },
                        { true },
                    )
                )
            }
        }

        for (clazz in candidateClasses) {
            val methods =
                clazz.declaredMethods.filter { it.isAnnotationPresent(MacrodocTest::class.java) }
            if (methods.isEmpty()) continue
            val classDesc = ClassTestDescriptor(uniqueId.append("class", clazz.name), clazz)
            for (m in methods.sortedBy { it.name }) {
                classDesc.addChild(
                    MethodTestDescriptor(
                        classDesc.uniqueId.append("method", m.name),
                        clazz,
                        m.name,
                    )
                )
            }
            root.addChild(classDesc)
        }
        return root
    }

    override fun execute(request: ExecutionRequest) {
        val listener = request.engineExecutionListener
        val root = request.rootTestDescriptor
        listener.executionStarted(root)
        for (classDesc in root.children) {
            listener.executionStarted(classDesc)
            for (methodDesc in classDesc.children) {
                val mtd = methodDesc as MethodTestDescriptor
                listener.executionStarted(mtd)
                val result = runCatching {
                    val instance = mtd.testClass.getDeclaredConstructor().newInstance()
                    val method = mtd.testClass.getDeclaredMethod(mtd.methodName)
                    method.invoke(instance)
                }
                result.fold(
                    onSuccess = {
                        listener.executionFinished(mtd, TestExecutionResult.successful())
                    },
                    onFailure = { err ->
                        val cause =
                            (err as? java.lang.reflect.InvocationTargetException)?.targetException
                                ?: err
                        listener.executionFinished(mtd, TestExecutionResult.failed(cause))
                    },
                )
            }
            listener.executionFinished(classDesc, TestExecutionResult.successful())
        }
        listener.executionFinished(root, TestExecutionResult.successful())
    }
}
